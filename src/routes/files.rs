use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Form,
};
use chrono::Utc;
use serde::Deserialize;
use tokio_util::io::ReaderStream;

use crate::error::AppError;
use crate::image;
use crate::models::FileRow;
use crate::security;
use crate::state::AppState;

const FILE_SELECT: &str = "SELECT id, sha256, mime, size_bytes, original_name, width, height,
        created_at, expires_at, delete_token_hash, uploader_kind, uploader_ref
 FROM files";

const FILE_CACHE_CONTROL: &str = "public, max-age=3600, stale-while-revalidate=60";

pub async fn get_file(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let id =
        normalize_id(&raw_id).ok_or_else(|| AppError::NotFound("file not found".to_string()))?;

    let row: Option<FileRow> = sqlx::query_as(&format!("{FILE_SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(&state.db)
        .await?;
    let row = row.ok_or_else(|| AppError::NotFound("file not found".to_string()))?;

    if row.is_expired(Utc::now().timestamp()) {
        return Err(AppError::Gone("file has expired".to_string()));
    }

    let etag = format!("\"{}\"", row.sha256);
    let last_modified =
        UNIX_EPOCH + Duration::from_secs(u64::try_from(row.created_at).unwrap_or(0));
    if is_not_modified(&headers, &etag, last_modified) {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        set_common_headers(response.headers_mut(), &etag, last_modified);
        return Ok(response);
    }

    let path = state.storage.blob_path(&row.sha256);
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!(
                id = %row.id,
                sha256 = %row.sha256,
                "blob missing for file"
            );
            return Err(AppError::NotFound("file not found".to_string()));
        }
        Err(error) => return Err(error.into()),
    };

    let body = Body::from_stream(ReaderStream::new(file));
    let mut response = Response::new(body);
    let response_headers = response.headers_mut();
    set_common_headers(response_headers, &etag, last_modified);

    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&row.mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if let Ok(value) = HeaderValue::from_str(&row.size_bytes.to_string()) {
        response_headers.insert(header::CONTENT_LENGTH, value);
    }
    response_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );

    let filename = safe_filename(row.original_name.as_deref(), &row.id, &row.mime);
    let disposition = if row.mime == "image/svg+xml" {
        // SVG can execute scripts when opened directly. Force download and
        // sandbox it even when an operator explicitly enables SVG uploads.
        response_headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
        );
        format!("attachment; filename=\"{filename}\"")
    } else {
        format!("inline; filename=\"{filename}\"")
    };
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        response_headers.insert(header::CONTENT_DISPOSITION, value);
    }

    Ok(response)
}

fn set_common_headers(headers: &mut HeaderMap, etag: &str, last_modified: SystemTime) {
    if let Ok(value) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, value);
    }
    if let Ok(value) = HeaderValue::from_str(&httpdate::fmt_http_date(last_modified)) {
        headers.insert(header::LAST_MODIFIED, value);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(FILE_CACHE_CONTROL),
    );
    // Images are public and may be embedded from any origin.
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
    headers.insert(
        HeaderName::from_static("accept-ranges"),
        HeaderValue::from_static("none"),
    );
}

fn is_not_modified(headers: &HeaderMap, etag: &str, last_modified: SystemTime) -> bool {
    if let Some(value) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    {
        return value.split(',').any(|candidate| {
            let candidate = candidate.trim();
            candidate == "*" || candidate == etag || candidate.strip_prefix("W/") == Some(etag)
        });
    }

    headers
        .get(header::IF_MODIFIED_SINCE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| httpdate::parse_http_date(value).ok())
        .is_some_and(|since| last_modified <= since)
}

fn safe_filename(original: Option<&str>, id: &str, mime: &str) -> String {
    let fallback = format!("{id}.{}", image::extension_for_mime(mime));
    let Some(name) = original else {
        return fallback;
    };
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);

    let mut sanitized = String::with_capacity(base.len().min(100));
    for character in base.chars().take(100) {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | ' ') {
            sanitized.push(character);
        } else {
            sanitized.push('_');
        }
    }
    if sanitized.trim_matches(['.', ' ', '_']).is_empty() {
        fallback
    } else {
        sanitized
    }
}

pub async fn delete_file(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let token = security::delete_token_from_headers(&headers)
        .ok_or_else(|| AppError::Unauthorized("missing delete token".to_string()))?;
    delete_with_token(&state, &raw_id, &token).await
}

#[derive(Debug, Deserialize)]
pub struct DeleteForm {
    pub token: Option<String>,
}

pub async fn delete_file_form(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
    Form(form): Form<DeleteForm>,
) -> Result<Response, AppError> {
    let token = form
        .token
        .or_else(|| security::delete_token_from_headers(&headers))
        .ok_or_else(|| AppError::Unauthorized("missing delete token".to_string()))?;
    delete_with_token(&state, &raw_id, &token).await
}

async fn delete_with_token(
    state: &AppState,
    raw_id: &str,
    token: &str,
) -> Result<Response, AppError> {
    let id =
        normalize_id(raw_id).ok_or_else(|| AppError::NotFound("file not found".to_string()))?;

    let row: Option<FileRow> = sqlx::query_as(&format!("{FILE_SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(&state.db)
        .await?;
    let row = row.ok_or_else(|| AppError::NotFound("file not found".to_string()))?;

    if !security::token_matches(&row.delete_token_hash, token) {
        return Err(AppError::Forbidden("invalid delete token".to_string()));
    }

    sqlx::query("DELETE FROM files WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await?;

    {
        let _lock = state.storage.lock.lock().await;
        if let Err(error) = state
            .storage
            .remove_blob_if_unreferenced(&state.db, &row.sha256)
            .await
        {
            tracing::warn!(%error, sha256 = %row.sha256, "failed to remove orphan blob");
        }
    }

    let mut response = (StatusCode::OK, "deleted\n").into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn normalize_id(raw: &str) -> Option<&str> {
    // Accept optional extension suffixes such as `id.png`.
    let id = raw.split('.').next().unwrap_or(raw);
    if id.len() < 4 || id.len() > 64 {
        return None;
    }
    if !id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return None;
    }
    Some(id)
}

#[cfg(test)]
mod tests {
    use super::{normalize_id, safe_filename};

    #[test]
    fn validates_ids() {
        assert_eq!(normalize_id("V1StGXR8_Z5j"), Some("V1StGXR8_Z5j"));
        assert_eq!(normalize_id("V1StGXR8_Z5j.png"), Some("V1StGXR8_Z5j"));
        assert_eq!(normalize_id("../etc/passwd"), None);
        assert_eq!(normalize_id("ab"), None);
        assert_eq!(normalize_id("has space"), None);
    }

    #[test]
    fn sanitizes_filenames() {
        assert_eq!(
            safe_filename(Some("../../evil\".png"), "abc", "image/png"),
            "evil_.png"
        );
        assert_eq!(safe_filename(None, "abc", "image/png"), "abc.png");
        assert_eq!(safe_filename(Some(".."), "abc", "image/png"), "abc.png");
    }
}
