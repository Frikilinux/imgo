use axum::http::{header, HeaderMap};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::AppError;
use crate::models::ApiKeyRow;

/// Only rewrite `last_used_at` when it is older than this, to avoid one SQLite
/// write (and one fsync) per authenticated request.
const LAST_USED_REFRESH_SECS: i64 = 300;

pub fn random_b64(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

const ID_ALPHABET: [char; 62] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I',
    'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', 'a', 'b',
    'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's', 't', 'u',
    'v', 'w', 'x', 'y', 'z',
];

/// Short, URL-safe public identifier. Uses only alphanumerics so IDs never
/// start with `-`/`_` and are pleasant to paste into shells and URLs.
pub fn generate_id() -> String {
    nanoid::nanoid!(12, &ID_ALPHABET)
}

pub fn generate_token() -> String {
    random_b64(32)
}

pub fn generate_api_key() -> String {
    format!("imgo_{}", random_b64(32))
}

pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn token_matches(stored_hash: &str, provided: &str) -> bool {
    let computed = hash_token(provided);
    computed.as_bytes().ct_eq(stored_hash.as_bytes()).into()
}

pub fn api_key_from_headers(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    {
        let value = value.trim();
        if let Some(token) = value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
        {
            return Some(token.trim().to_string());
        }
    }
    headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
}

pub fn delete_token_from_headers(headers: &HeaderMap) -> Option<String> {
    // `X-Delete-Token` wins over `Authorization`, because API-key clients often
    // send their API key in `Authorization` and the delete token separately.
    if let Some(token) = headers
        .get("x-delete-token")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(token.to_string());
    }

    let value = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())?
        .trim();
    for scheme in ["Bearer ", "bearer ", "Token "] {
        if let Some(token) = value.strip_prefix(scheme) {
            let token = token.trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    None
}

/// Validates the required API key from the request headers.
pub async fn authenticate(
    pool: &sqlx::SqlitePool,
    headers: &HeaderMap,
) -> Result<ApiKeyRow, AppError> {
    let raw = api_key_from_headers(headers).ok_or_else(|| {
        AppError::Unauthorized(
            "an API key is required; send 'Authorization: Bearer <key>' or 'X-API-Key: <key>'"
                .to_string(),
        )
    })?;

    let raw = raw.trim();
    if raw.is_empty() {
        return Err(AppError::Unauthorized("empty API key".to_string()));
    }

    let hash = hash_token(raw);
    let key: Option<ApiKeyRow> = sqlx::query_as(
        "SELECT id, name, key_prefix, created_at, last_used_at, revoked_at
         FROM api_keys WHERE key_hash = ? AND revoked_at IS NULL",
    )
    .bind(&hash)
    .fetch_optional(pool)
    .await?;

    let key = key.ok_or_else(|| AppError::Unauthorized("invalid API key".to_string()))?;

    let now = chrono::Utc::now().timestamp();
    let refresh = sqlx::query(
        "UPDATE api_keys SET last_used_at = ?
         WHERE id = ? AND (last_used_at IS NULL OR last_used_at < ?)",
    )
    .bind(now)
    .bind(key.id)
    .bind(now - LAST_USED_REFRESH_SECS)
    .execute(pool)
    .await;
    if let Err(error) = refresh {
        // Usage telemetry must never fail an otherwise valid request.
        tracing::warn!(%error, api_key_id = key.id, "failed to update last_used_at");
    }

    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_hashing_roundtrips() {
        let token = generate_token();
        let hash = hash_token(&token);
        assert!(token_matches(&hash, &token));
        assert!(!token_matches(&hash, "wrong"));
    }

    #[test]
    fn api_keys_have_prefix() {
        assert!(generate_api_key().starts_with("imgo_"));
    }
}
