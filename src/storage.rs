use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use tokio::sync::Mutex;

use crate::config::StorageConfig;

/// Local, content-addressed blob storage.
///
/// Blobs live at `<blobs>/ab/cd/<sha256>`. The `lock` must be held while
/// checking whether a blob exists, renaming a temp file into place, inserting
/// the corresponding database row, and while garbage-collecting a blob. That
/// serializes upload finalization against cleanup and avoids deleting a blob
/// that another request is about to reference.
#[derive(Debug)]
pub struct Storage {
    pub dir: PathBuf,
    pub blobs: PathBuf,
    pub tmp: PathBuf,
    pub lock: Arc<Mutex<()>>,
}

impl Storage {
    pub fn new(config: &StorageConfig) -> Self {
        Self {
            dir: config.dir.clone(),
            blobs: config.blobs_dir.clone(),
            tmp: config.tmp_dir.clone(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub async fn ensure_dirs(&self) -> anyhow::Result<()> {
        for dir in [&self.dir, &self.blobs, &self.tmp] {
            tokio::fs::create_dir_all(dir)
                .await
                .with_context(|| format!("failed to create {}", dir.display()))?;
        }
        Ok(())
    }

    pub fn blob_path(&self, sha256: &str) -> PathBuf {
        if sha256.len() < 4 || !sha256.is_ascii() {
            return self.blobs.join(sha256);
        }
        self.blobs
            .join(&sha256[0..2])
            .join(&sha256[2..4])
            .join(sha256)
    }

    pub fn temp_path(&self) -> PathBuf {
        self.tmp.join(format!("{}.part", nanoid::nanoid!(21)))
    }

    /// Returns whether the blob exists and has the expected size.
    pub async fn blob_is_intact(&self, sha256: &str, expected_size: u64) -> bool {
        match tokio::fs::metadata(self.blob_path(sha256)).await {
            Ok(metadata) => metadata.is_file() && metadata.len() == expected_size,
            Err(_) => false,
        }
    }

    /// Moves a finished temp file into the blob store.
    ///
    /// Caller must hold `self.lock`. Returns `true` when the blob was newly
    /// created and `false` when an identical blob already existed (in which
    /// case the temp file is removed).
    pub async fn place_blob(&self, sha256: &str, temp: &Path) -> std::io::Result<bool> {
        let destination = self.blob_path(sha256);
        if tokio::fs::metadata(&destination).await.is_ok() {
            let _ = tokio::fs::remove_file(temp).await;
            return Ok(false);
        }
        self.move_into_place(temp, &destination).await?;
        Ok(true)
    }

    /// Writes `temp` over the blob path, replacing a missing or truncated file.
    ///
    /// Caller must hold `self.lock`.
    pub async fn restore_blob(&self, sha256: &str, temp: &Path) -> std::io::Result<()> {
        self.move_into_place(temp, &self.blob_path(sha256)).await
    }

    async fn move_into_place(&self, temp: &Path, destination: &Path) -> std::io::Result<()> {
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        match tokio::fs::rename(temp, destination).await {
            Ok(()) => Ok(()),
            Err(rename_error) => {
                // `tmp_dir` and `blobs_dir` may live on different filesystems,
                // where rename(2) fails with EXDEV. Fall back to a copy.
                match tokio::fs::copy(temp, destination).await {
                    Ok(_) => {
                        let _ = tokio::fs::remove_file(temp).await;
                        Ok(())
                    }
                    Err(copy_error) => Err(std::io::Error::new(
                        copy_error.kind(),
                        format!(
                            "failed to move upload into the blob store: \
                             rename error: {rename_error}; copy error: {copy_error}"
                        ),
                    )),
                }
            }
        }
    }

    /// Removes a blob if no database row references it anymore.
    ///
    /// Caller must hold `self.lock`.
    pub async fn remove_blob_if_unreferenced(
        &self,
        pool: &sqlx::SqlitePool,
        sha256: &str,
    ) -> anyhow::Result<bool> {
        let references: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files WHERE sha256 = ?")
            .bind(sha256)
            .fetch_one(pool)
            .await?;
        if references > 0 {
            return Ok(false);
        }

        let path = self.blob_path(sha256);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Removes stale temp files left behind by interrupted uploads.
    pub async fn cleanup_tmp(&self, older_than_secs: u64) -> anyhow::Result<usize> {
        let mut removed = 0usize;
        let mut entries = match tokio::fs::read_dir(&self.tmp).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };

        let now = std::time::SystemTime::now();
        while let Some(entry) = entries.next_entry().await? {
            let metadata = match entry.metadata().await {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if !metadata.is_file() {
                continue;
            }
            let age = metadata
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .map(|age| age.as_secs())
                .unwrap_or(0);
            if age >= older_than_secs && tokio::fs::remove_file(entry.path()).await.is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Removes blobs that are no longer referenced by any database row.
    ///
    /// Only files older than `older_than_secs` are considered, so a blob that
    /// was just written but whose row is not committed yet is never touched.
    /// Each candidate is re-checked against the database while holding the
    /// storage lock, which serializes the removal against upload finalization.
    pub async fn sweep_orphan_blobs(
        &self,
        pool: &sqlx::SqlitePool,
        older_than_secs: u64,
    ) -> anyhow::Result<usize> {
        let mut removed = 0usize;
        let now = std::time::SystemTime::now();

        let mut shards = match tokio::fs::read_dir(&self.blobs).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };

        while let Some(shard) = shards.next_entry().await? {
            if !shard.file_type().await?.is_dir() {
                continue;
            }
            let mut buckets = match tokio::fs::read_dir(shard.path()).await {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            while let Some(bucket) = buckets.next_entry().await? {
                if !bucket.file_type().await?.is_dir() {
                    continue;
                }
                let mut blobs = match tokio::fs::read_dir(bucket.path()).await {
                    Ok(entries) => entries,
                    Err(_) => continue,
                };
                while let Some(blob) = blobs.next_entry().await? {
                    if !blob.file_type().await?.is_file() {
                        continue;
                    }
                    let age = blob
                        .metadata()
                        .await
                        .ok()
                        .and_then(|metadata| metadata.modified().ok())
                        .and_then(|modified| now.duration_since(modified).ok())
                        .map(|age| age.as_secs())
                        .unwrap_or(0);
                    if age < older_than_secs {
                        continue;
                    }
                    let Ok(file_name) = blob.file_name().into_string() else {
                        continue;
                    };

                    let _lock = self.lock.lock().await;
                    let references: i64 =
                        sqlx::query_scalar("SELECT COUNT(*) FROM files WHERE sha256 = ?")
                            .bind(&file_name)
                            .fetch_one(pool)
                            .await?;
                    if references == 0 && tokio::fs::remove_file(blob.path()).await.is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shards_blob_paths() {
        let storage = Storage::new(&StorageConfig::default());
        let path = storage.blob_path("abcdef0123456789");
        assert!(path.ends_with("ab/cd/abcdef0123456789"));
    }
}
