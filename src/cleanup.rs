use chrono::Utc;

use crate::state::AppState;

#[derive(Debug, Default)]
pub struct CleanupStats {
    pub expired_files: usize,
    pub removed_blobs: usize,
    pub removed_temp_files: usize,
    pub removed_orphan_blobs: usize,
}

pub async fn run(state: AppState) {
    let interval_secs = state.cfg.retention.cleanup_interval_secs.max(30);
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        ticker.tick().await;
        match cleanup_once(&state).await {
            Ok(stats) => {
                if stats.expired_files > 0
                    || stats.removed_blobs > 0
                    || stats.removed_temp_files > 0
                    || stats.removed_orphan_blobs > 0
                {
                    tracing::info!(
                        expired_files = stats.expired_files,
                        removed_blobs = stats.removed_blobs,
                        removed_temp_files = stats.removed_temp_files,
                        removed_orphan_blobs = stats.removed_orphan_blobs,
                        "cleanup finished"
                    );
                }
            }
            Err(error) => tracing::warn!(%error, "cleanup failed"),
        }
    }
}

pub async fn cleanup_once(state: &AppState) -> anyhow::Result<CleanupStats> {
    let mut stats = CleanupStats::default();
    let now = Utc::now().timestamp();

    // A temp file older than twice the request timeout can no longer belong to
    // an in-flight upload.
    let stale_after = state
        .cfg
        .server
        .request_timeout_secs
        .saturating_mul(2)
        .max(600);
    stats.removed_temp_files = state.storage.cleanup_tmp(stale_after).await?;

    let expired_shas: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT sha256 FROM files
         WHERE expires_at IS NOT NULL AND expires_at <= ?",
    )
    .bind(now)
    .fetch_all(&state.db)
    .await?;

    if !expired_shas.is_empty() {
        let result =
            sqlx::query("DELETE FROM files WHERE expires_at IS NOT NULL AND expires_at <= ?")
                .bind(now)
                .execute(&state.db)
                .await?;
        stats.expired_files = result.rows_affected() as usize;

        // Take the lock per blob so upload finalization is not blocked for the
        // whole sweep.
        for sha in &expired_shas {
            let _lock = state.storage.lock.lock().await;
            if state
                .storage
                .remove_blob_if_unreferenced(&state.db, sha)
                .await?
            {
                stats.removed_blobs += 1;
            }
        }
    }

    // Blobs whose row was never committed (crash between rename and INSERT, or
    // a failed insert) are invisible to the expiry sweep above.
    stats.removed_orphan_blobs = state
        .storage
        .sweep_orphan_blobs(&state.db, stale_after)
        .await?;

    state.limiter.cleanup();

    // Refresh SQLite's query planner statistics.
    if let Err(error) = sqlx::query("PRAGMA optimize").execute(&state.db).await {
        tracing::debug!(%error, "PRAGMA optimize failed");
    }

    Ok(stats)
}
