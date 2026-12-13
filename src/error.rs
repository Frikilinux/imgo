use axum::{
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Gone(String),
    #[error("file too large")]
    PayloadTooLarge,
    #[error("{0}")]
    UnsupportedMedia(String),
    #[error("rate limited")]
    TooManyRequests(u64),
    #[error("{0}")]
    QuotaExceeded(String),
    #[error("storage is full")]
    StorageFull,
    #[error("request timed out")]
    Timeout,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for AppError {
    fn from(value: sqlx::Error) -> Self {
        Self::Internal(value.into())
    }
}

impl From<std::io::Error> for AppError {
    fn from(value: std::io::Error) -> Self {
        // ENOSPC: the disk backing the blob store is full.
        if value.raw_os_error() == Some(28) {
            return Self::StorageFull;
        }
        Self::Internal(value.into())
    }
}

impl From<axum::extract::multipart::MultipartError> for AppError {
    fn from(value: axum::extract::multipart::MultipartError) -> Self {
        if value.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Self::PayloadTooLarge
        } else {
            Self::BadRequest(format!("invalid multipart payload: {value}"))
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code, message, retry_after) = match self {
            AppError::BadRequest(message) => {
                (StatusCode::BAD_REQUEST, "bad_request", message, None)
            }
            AppError::Unauthorized(message) => {
                (StatusCode::UNAUTHORIZED, "unauthorized", message, None)
            }
            AppError::Forbidden(message) => (StatusCode::FORBIDDEN, "forbidden", message, None),
            AppError::NotFound(message) => (StatusCode::NOT_FOUND, "not_found", message, None),
            AppError::Gone(message) => (StatusCode::GONE, "gone", message, None),
            AppError::PayloadTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "uploaded file is too large".to_string(),
                None,
            ),
            AppError::UnsupportedMedia(message) => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                message,
                None,
            ),
            AppError::TooManyRequests(retry) => (
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "too many uploads, slow down".to_string(),
                Some(retry),
            ),
            AppError::QuotaExceeded(message) => (
                StatusCode::INSUFFICIENT_STORAGE,
                "quota_exceeded",
                message,
                None,
            ),
            AppError::StorageFull => (
                StatusCode::INSUFFICIENT_STORAGE,
                "storage_full",
                "the server is out of storage space".to_string(),
                None,
            ),
            AppError::Timeout => (
                StatusCode::REQUEST_TIMEOUT,
                "request_timeout",
                "the request took too long".to_string(),
                None,
            ),
            AppError::Internal(error) => {
                tracing::error!("internal error: {error:#}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "internal server error".to_string(),
                    None,
                )
            }
        };

        let body = Json(json!({
            "error": {
                "code": code,
                "message": message,
            }
        }));
        let mut response = (status, body).into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(seconds) = retry_after {
            if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
        }
        response
    }
}
