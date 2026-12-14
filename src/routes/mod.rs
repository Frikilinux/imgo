pub mod files;
pub mod health;
pub mod upload;

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Router,
};
use tower_http::cors::CorsLayer;

use crate::error::AppError;
use crate::state::AppState;

pub fn router(state: AppState) -> Router {
    let max_body = state
        .cfg
        .server
        .max_upload_bytes
        .saturating_add(1024 * 1024);

    let upload_route = post(upload::upload).layer(DefaultBodyLimit::max(max_body));
    let timeout = Duration::from_secs(state.cfg.server.request_timeout_secs.max(5));

    let mut app = Router::new()
        .route("/", get(index))
        .route("/healthz", get(health::health))
        .route("/upload", upload_route)
        .route("/{id}", get(files::get_file).delete(files::delete_file))
        .route("/{id}/delete", post(files::delete_file_form))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(timeout, request_timeout))
        .layer(middleware::from_fn_with_state(state.clone(), access_log));

    if !state.cfg.server.cors_origins.is_empty() {
        app = app.layer(cors_layer(&state));
    }

    app
}

async fn request_timeout(
    State(duration): State<Duration>,
    request: Request,
    next: Next,
) -> Response {
    match tokio::time::timeout(duration, next.run(request)).await {
        Ok(response) => response,
        Err(_) => AppError::Timeout.into_response(),
    }
}

async fn access_log(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let request_id = nanoid::nanoid!(12);
    let client_ip = if state.cfg.logging.log_client_ip {
        request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(address)| {
                state.client_ip(address.ip(), request.headers()).to_string()
            })
    } else {
        None
    };

    let started = Instant::now();
    let mut response = next.run(request).await;
    let status = response.status().as_u16();
    let latency_ms = started.elapsed().as_millis() as u64;
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-request-id"), value);
    }

    let ip = client_ip.as_deref().unwrap_or("-");
    if path == "/healthz" {
        tracing::debug!(
            %request_id,
            %method,
            path,
            ip,
            status,
            latency_ms,
            "request"
        );
    } else {
        tracing::info!(
            %request_id,
            %method,
            path,
            ip,
            status,
            latency_ms,
            "request"
        );
    }
    response
}

async fn index(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let api_base = state.public_base_url(&state.cfg.server.api_public_url, peer.ip(), &headers);
    let files_base = state.public_base_url(&state.cfg.server.files_public_url, peer.ip(), &headers);

    if !state.cfg.ui.enabled {
        return no_cache(Html(
            "<!doctype html><meta charset=\"utf-8\"><title>imgo</title>\
             <p>API only. POST multipart/form-data to <code>/upload</code> \
             with an API key.</p>"
                .to_string(),
        ));
    }

    let mut expiry_options = String::new();
    for expiry in &state.cfg.upload.allowed_expiries {
        let selected = if expiry == &state.cfg.upload.default_expiry {
            " selected"
        } else {
            ""
        };
        let _ = write!(
            expiry_options,
            "<option value=\"{}\"{}>{}</option>",
            escape_html(expiry),
            selected,
            escape_html(expiry)
        );
    }

    let accept_mime = escape_html(&state.cfg.upload.allowed_mime.join(","));
    let mime_labels = state
        .cfg
        .upload
        .allowed_mime
        .iter()
        .map(|mime| {
            let label = match mime.as_str() {
                "image/png" => "PNG".to_string(),
                "image/jpeg" => "JPEG".to_string(),
                "image/gif" => "GIF".to_string(),
                "image/webp" => "WebP".to_string(),
                "image/avif" => "AVIF".to_string(),
                "image/svg+xml" => "SVG".to_string(),
                other => other
                    .strip_prefix("image/")
                    .unwrap_or(other)
                    .to_ascii_uppercase(),
            };
            escape_html(&label)
        })
        .collect::<Vec<_>>()
        .join(", ");
    let privacy_checked = if state.cfg.upload.privacy {
        " checked"
    } else {
        ""
    };

    let html = include_str!("../../static/index.html")
        .replace("{{API_URL}}", &escape_html(&api_base))
        .replace("{{FILES_URL}}", &escape_html(&files_base))
        .replace("{{EXPIRY_OPTIONS}}", &expiry_options)
        .replace("{{ACCEPT_MIME}}", &accept_mime)
        .replace("{{MIME_LABELS}}", &mime_labels)
        .replace("{{PRIVACY_CHECKED}}", privacy_checked)
        .replace(
            "{{MAX_UPLOAD_BYTES}}",
            &state.cfg.server.max_upload_bytes.to_string(),
        )
        .replace(
            "{{MAX_UPLOAD}}",
            &format!(
                "{:.1} MiB",
                state.cfg.server.max_upload_bytes as f64 / (1024.0 * 1024.0)
            ),
        );
    no_cache(Html(html))
}

/// The landing page embeds configuration values (public URLs, limits), so it
/// must be revalidated instead of served from a stale browser cache.
fn no_cache(html: Html<String>) -> Response {
    let mut response = html.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

fn escape_html(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for character in input.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn cors_layer(state: &AppState) -> CorsLayer {
    let origins: Vec<HeaderValue> = state
        .cfg
        .server
        .cors_origins
        .iter()
        .filter_map(|origin| HeaderValue::from_str(origin).ok())
        .collect();

    CorsLayer::new()
        .allow_origin(origins)
        .allow_methods([
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            HeaderName::from_static("x-api-key"),
            HeaderName::from_static("x-delete-token"),
        ])
}

#[cfg(test)]
mod tests {
    use super::escape_html;

    #[test]
    fn escapes_html() {
        assert_eq!(
            escape_html("<script>\"x\" & 'y'</script>"),
            "&lt;script&gt;&quot;x&quot; &amp; &#39;y&#39;&lt;/script&gt;"
        );
    }
}
