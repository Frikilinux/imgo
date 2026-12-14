use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use axum::{
    extract::{
        multipart::{Multipart, MultipartRejection},
        ConnectInfo, Query, State,
    },
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::config::DedupMode;
use crate::error::AppError;
use crate::image;
use crate::metadata;
use crate::models::FileRow;
use crate::security;
use crate::state::AppState;

const PREFIX_LIMIT: usize = 64 * 1024;

#[derive(Debug, Default, Deserialize)]
pub struct UploadQuery {
    pub format: Option<String>,
    pub privacy: Option<String>,
}

#[derive(Debug)]
struct TempGuard {
    path: PathBuf,
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        // `unlink` is a single non-blocking syscall on the hot path; using the
        // async variant here would require a runtime in `Drop`.
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Debug)]
struct ReceivedUpload {
    guard: TempGuard,
    sha256: String,
    prefix: Vec<u8>,
    size: usize,
    original_name: Option<String>,
    expires_param: Option<String>,
    format_param: Option<String>,
    privacy_param: Option<String>,
}

impl ReceivedUpload {
    fn temp_path(&self) -> &Path {
        &self.guard.path
    }
}

#[derive(Debug)]
struct UploadedFile {
    id: String,
    mime: String,
    size_bytes: i64,
    width: Option<i64>,
    height: Option<i64>,
    expires_at: Option<i64>,
    delete_token: Option<String>,
}

#[derive(Debug, Serialize)]
struct UploadJson {
    url: String,
    id: String,
    mime: String,
    size: i64,
    width: Option<i64>,
    height: Option<i64>,
    expires_at: Option<String>,
    delete_token: Option<String>,
    deduplicated: bool,
}

pub async fn upload(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<UploadQuery>,
    multipart: Result<Multipart, MultipartRejection>,
) -> Result<Response, AppError> {
    let cfg = &state.cfg;
    let api_key = security::authenticate(&state.db, &headers).await?;
    let client_ip = state.client_ip(peer.ip(), &headers);
    let files_base = state.public_base_url(&cfg.server.files_public_url, peer.ip(), &headers);

    let rate_key = format!("key:{}", api_key.id);
    if let Err(retry_after) = state.limiter.check(&rate_key) {
        tracing::warn!(
            ip = %client_ip,
            api_key_id = api_key.id,
            retry_after_secs = retry_after,
            "rate limit exceeded"
        );
        return Err(AppError::TooManyRequests(retry_after));
    }

    let multipart = multipart.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            AppError::PayloadTooLarge
        } else {
            AppError::BadRequest(format!(
                "invalid multipart payload: {}",
                rejection.body_text()
            ))
        }
    })?;

    let mut received = receive(&state, multipart, cfg.server.max_upload_bytes).await?;

    let detected = image::detect(&received.prefix, cfg.upload.allow_svg)
        .map_err(AppError::UnsupportedMedia)?;
    if !image::is_allowed(&detected.mime, &cfg.upload.allowed_mime) {
        return Err(AppError::UnsupportedMedia(format!(
            "content type '{}' is not allowed",
            detected.mime
        )));
    }

    let expires_at = cfg
        .upload
        .resolve_expiry(received.expires_param.as_deref())
        .map_err(|error| AppError::BadRequest(error.to_string()))?;

    let requested_privacy = received
        .privacy_param
        .as_deref()
        .or(query.privacy.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let privacy = match requested_privacy {
        None => cfg.upload.privacy,
        Some(value) => parse_privacy(value).ok_or_else(|| {
            AppError::BadRequest(format!(
                "invalid privacy value '{value}': expected true/false or 1/0"
            ))
        })?,
    };
    if privacy {
        apply_privacy(&state, &mut received, &detected.mime).await?;
    }

    let requested_format = received.format_param.as_deref().or(query.format.as_deref());
    let wants_json = wants_json(&headers, requested_format);

    // Serialize dedup, quota checks and finalization against cleanup.
    let _lock = state.storage.lock.lock().await;

    if cfg.dedup.mode != DedupMode::Off {
        let existing = find_duplicate(&state, &received.sha256, api_key.id, cfg.dedup.mode).await?;
        if let Some(existing) = existing {
            if !state
                .storage
                .blob_is_intact(&received.sha256, received.size as u64)
                .await
            {
                tracing::warn!(
                    id = %existing.id,
                    sha256 = %received.sha256,
                    "deduplicated blob is missing or truncated; restoring it"
                );
                state
                    .storage
                    .restore_blob(&received.sha256, received.temp_path())
                    .await?;
            }
            tracing::info!(
                id = %existing.id,
                ip = %client_ip,
                api_key_id = api_key.id,
                deduplicated = true,
                "upload"
            );
            let uploaded = UploadedFile {
                id: existing.id,
                mime: existing.mime,
                size_bytes: existing.size_bytes,
                width: existing.width,
                height: existing.height,
                expires_at: existing.expires_at,
                delete_token: None,
            };
            return Ok(upload_response(&files_base, &uploaded, true, wants_json));
        }
    }

    enforce_quota(&state, api_key.id, received.size).await?;

    let id = security::generate_id();
    let delete_token = security::generate_token();
    let delete_token_hash = security::hash_token(&delete_token);
    let created_at = Utc::now().timestamp();
    let width = detected.width.map(i64::from);
    let height = detected.height.map(i64::from);
    let size_bytes = i64::try_from(received.size).unwrap_or(i64::MAX);

    let blob_was_new = state
        .storage
        .place_blob(&received.sha256, received.temp_path())
        .await?;

    let insert = sqlx::query(
        "INSERT INTO files (
            id, sha256, mime, size_bytes, original_name, width, height,
            created_at, expires_at, delete_token_hash, uploader_kind, uploader_ref
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&received.sha256)
    .bind(&detected.mime)
    .bind(size_bytes)
    .bind(&received.original_name)
    .bind(width)
    .bind(height)
    .bind(created_at)
    .bind(expires_at)
    .bind(&delete_token_hash)
    .bind("api_key")
    .bind(api_key.id.to_string())
    .execute(&state.db)
    .await;

    if let Err(error) = insert {
        if blob_was_new {
            let _ = tokio::fs::remove_file(state.storage.blob_path(&received.sha256)).await;
        }
        return Err(error.into());
    }

    if blob_was_new {
        tracing::debug!(sha256 = %received.sha256, "stored new blob");
    }
    tracing::info!(
        id = %id,
        ip = %client_ip,
        api_key_id = api_key.id,
        mime = %detected.mime,
        size = received.size as u64,
        "upload stored"
    );

    let uploaded = UploadedFile {
        id,
        mime: detected.mime,
        size_bytes,
        width,
        height,
        expires_at,
        delete_token: Some(delete_token),
    };
    Ok(upload_response(&files_base, &uploaded, false, wants_json))
}

/// Streams the multipart body to a temp file, hashing it and keeping the first
/// bytes for content detection.
async fn receive(
    state: &AppState,
    mut multipart: Multipart,
    max_upload: usize,
) -> Result<ReceivedUpload, AppError> {
    let temp_path = state.storage.temp_path();
    let guard = TempGuard {
        path: temp_path.clone(),
    };
    let mut file = tokio::fs::File::create(&temp_path).await?;

    let mut hasher = Sha256::new();
    let mut prefix: Vec<u8> = Vec::with_capacity(PREFIX_LIMIT);
    let mut size: usize = 0;
    let mut original_name: Option<String> = None;
    let mut expires_param: Option<String> = None;
    let mut format_param: Option<String> = None;
    let mut privacy_param: Option<String> = None;
    let mut got_file = false;

    while let Some(field) = multipart.next_field().await? {
        let field_name = field.name().unwrap_or_default().to_string();
        match field_name.as_str() {
            "file" if !got_file => {
                got_file = true;
                original_name = field.file_name().map(str::to_owned);
                let mut field = field;
                while let Some(chunk) = field.next().await {
                    let chunk = chunk?;
                    if size + chunk.len() > max_upload {
                        return Err(AppError::PayloadTooLarge);
                    }
                    if prefix.len() < PREFIX_LIMIT {
                        let take = (PREFIX_LIMIT - prefix.len()).min(chunk.len());
                        prefix.extend_from_slice(&chunk[..take]);
                    }
                    hasher.update(&chunk);
                    file.write_all(&chunk).await?;
                    size += chunk.len();
                }
            }
            "expires" if expires_param.is_none() => {
                expires_param = Some(read_text_field(field, 64).await?);
            }
            "format" if format_param.is_none() => {
                format_param = Some(read_text_field(field, 16).await?);
            }
            "privacy" if privacy_param.is_none() => {
                privacy_param = Some(read_text_field(field, 16).await?);
            }
            _ => {
                // Drain unknown fields (and duplicate file fields) so the
                // multipart parser can reach the end of the body.
                let mut field = field;
                while let Some(chunk) = field.next().await {
                    chunk?;
                }
            }
        }
    }

    if !got_file {
        return Err(AppError::BadRequest(
            "missing 'file' field in multipart body".to_string(),
        ));
    }
    if size == 0 {
        return Err(AppError::BadRequest("uploaded file is empty".to_string()));
    }

    file.flush().await?;
    if state.cfg.storage.fsync {
        file.sync_data().await?;
    }
    drop(file);

    Ok(ReceivedUpload {
        guard,
        sha256: hex::encode(hasher.finalize()),
        prefix,
        size,
        original_name,
        expires_param,
        format_param,
        privacy_param,
    })
}

fn parse_privacy(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Replaces the uploaded temp file with a metadata-stripped copy and drops
/// the original filename. The hash and size are recomputed over the cleaned
/// bytes so deduplication and ETags reflect what is actually served.
async fn apply_privacy(
    state: &AppState,
    received: &mut ReceivedUpload,
    mime: &str,
) -> Result<(), AppError> {
    let raw = tokio::fs::read(received.temp_path()).await?;
    let cleaned = metadata::strip(mime, &raw);
    received.original_name = None;
    if cleaned == raw {
        return Ok(());
    }

    let temp_path = state.storage.temp_path();
    let guard = TempGuard {
        path: temp_path.clone(),
    };
    let mut file = tokio::fs::File::create(&temp_path).await?;
    file.write_all(&cleaned).await?;
    file.flush().await?;
    if state.cfg.storage.fsync {
        file.sync_data().await?;
    }
    drop(file);

    let mut hasher = Sha256::new();
    hasher.update(&cleaned);
    received.guard = guard;
    received.sha256 = hex::encode(hasher.finalize());
    received.size = cleaned.len();
    received.prefix = cleaned[..cleaned.len().min(PREFIX_LIMIT)].to_vec();
    Ok(())
}

async fn find_duplicate(
    state: &AppState,
    sha256: &str,
    api_key_id: i64,
    mode: DedupMode,
) -> Result<Option<FileRow>, AppError> {
    let now = Utc::now().timestamp();
    let row = match mode {
        DedupMode::Global => {
            sqlx::query_as(
                "SELECT id, sha256, mime, size_bytes, original_name, width, height,
                        created_at, expires_at, delete_token_hash, uploader_kind, uploader_ref
                 FROM files
                 WHERE sha256 = ? AND (expires_at IS NULL OR expires_at > ?)
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(sha256)
            .bind(now)
            .fetch_optional(&state.db)
            .await?
        }
        DedupMode::PerUploader => {
            sqlx::query_as(
                "SELECT id, sha256, mime, size_bytes, original_name, width, height,
                        created_at, expires_at, delete_token_hash, uploader_kind, uploader_ref
                 FROM files
                 WHERE sha256 = ? AND (expires_at IS NULL OR expires_at > ?)
                   AND uploader_kind = 'api_key' AND uploader_ref = ?
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(sha256)
            .bind(now)
            .bind(api_key_id.to_string())
            .fetch_optional(&state.db)
            .await?
        }
        DedupMode::Off => None,
    };
    Ok(row)
}

async fn enforce_quota(state: &AppState, api_key_id: i64, incoming: usize) -> Result<(), AppError> {
    let limits = &state.cfg.limits;
    if limits.max_files_per_uploader == 0 && limits.max_bytes_per_uploader == 0 {
        return Ok(());
    }

    let uploader_ref = api_key_id.to_string();

    if limits.max_files_per_uploader > 0 {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM files
             WHERE uploader_kind = 'api_key' AND uploader_ref = ?",
        )
        .bind(&uploader_ref)
        .fetch_one(&state.db)
        .await?;
        if count as u64 >= u64::from(limits.max_files_per_uploader) {
            return Err(AppError::QuotaExceeded(format!(
                "file quota reached: at most {} files per API key",
                limits.max_files_per_uploader
            )));
        }
    }

    if limits.max_bytes_per_uploader > 0 {
        let used: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM files
             WHERE uploader_kind = 'api_key' AND uploader_ref = ?",
        )
        .bind(&uploader_ref)
        .fetch_one(&state.db)
        .await?;
        let used = u64::try_from(used).unwrap_or(0);
        let incoming = u64::try_from(incoming).unwrap_or(u64::MAX);
        if used.saturating_add(incoming) > limits.max_bytes_per_uploader {
            return Err(AppError::QuotaExceeded(format!(
                "storage quota reached: at most {} bytes per API key",
                limits.max_bytes_per_uploader
            )));
        }
    }

    Ok(())
}

async fn read_text_field(
    mut field: axum::extract::multipart::Field<'_>,
    limit: usize,
) -> Result<String, AppError> {
    let mut buffer = Vec::new();
    while let Some(chunk) = field.next().await {
        let chunk = chunk?;
        if buffer.len() + chunk.len() > limit {
            return Err(AppError::BadRequest("form field is too large".to_string()));
        }
        buffer.extend_from_slice(&chunk);
    }
    String::from_utf8(buffer)
        .map_err(|_| AppError::BadRequest("form field is not valid UTF-8".to_string()))
}

fn wants_json(headers: &HeaderMap, format: Option<&str>) -> bool {
    if format.is_some_and(|format| format.eq_ignore_ascii_case("json")) {
        return true;
    }
    headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(',').any(|part| {
                part.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
        })
}

fn upload_response(
    files_base: &str,
    uploaded: &UploadedFile,
    deduplicated: bool,
    wants_json: bool,
) -> Response {
    let url = format!(
        "{}/{}.{}",
        files_base.trim_end_matches('/'),
        uploaded.id,
        image::extension_for_mime(&uploaded.mime)
    );
    let expires_at = uploaded.expires_at.and_then(|timestamp| {
        DateTime::<Utc>::from_timestamp(timestamp, 0).map(|date| date.to_rfc3339())
    });

    let mut response = if wants_json {
        Json(UploadJson {
            url,
            id: uploaded.id.clone(),
            mime: uploaded.mime.clone(),
            size: uploaded.size_bytes,
            width: uploaded.width,
            height: uploaded.height,
            expires_at: expires_at.clone(),
            delete_token: uploaded.delete_token.clone(),
            deduplicated,
        })
        .into_response()
    } else {
        (StatusCode::OK, format!("{}\n", url)).into_response()
    };

    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        HeaderName::from_static("x-deduplicated"),
        HeaderValue::from_static(if deduplicated { "true" } else { "false" }),
    );
    if let Some(token) = &uploaded.delete_token {
        if let Ok(value) = HeaderValue::from_str(token) {
            headers.insert(HeaderName::from_static("x-delete-token"), value);
        }
    }
    if let Some(expires) = &expires_at {
        if let Ok(value) = HeaderValue::from_str(expires) {
            headers.insert(HeaderName::from_static("x-expires-at"), value);
        }
    }
    response
}
