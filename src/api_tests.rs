use std::net::SocketAddr;

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{header, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use crate::config::{ClientIpSource, Config, DatabaseConfig, ServerConfig, StorageConfig};
use crate::state::AppState;

// 1x1 transparent PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

fn png_with_text(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&PNG[..33]); // signature + IHDR
    out.extend_from_slice(&(text.len() as u32).to_be_bytes());
    out.extend_from_slice(b"tEXt");
    out.extend_from_slice(text);
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&PNG[33..]);
    out
}

async fn test_state_with(configure: impl FnOnce(&mut Config)) -> (AppState, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut cfg = Config {
        server: ServerConfig {
            bind: "127.0.0.1:0".into(),
            api_public_url: "http://api.test".into(),
            files_public_url: "http://files.test".into(),
            client_ip_source: ClientIpSource::Direct,
            trusted_proxies: Vec::new(),
            cors_origins: Vec::new(),
            ..Default::default()
        },
        storage: StorageConfig {
            dir: data.clone(),
            blobs_dir: data.join("blobs"),
            tmp_dir: data.join("tmp"),
            fsync: false,
        },
        database: DatabaseConfig {
            url: format!("sqlite://{}?mode=rwc", dir.path().join("test.db").display()),
            max_connections: 1,
        },
        ..Default::default()
    };
    configure(&mut cfg);
    cfg.normalize();
    cfg.validate().unwrap();

    let pool = crate::db::init(&cfg.database).await.unwrap();
    let state = AppState::new(cfg, pool).unwrap();
    state.storage.ensure_dirs().await.unwrap();
    (state, dir)
}

async fn test_state() -> (AppState, tempfile::TempDir) {
    test_state_with(|_| {}).await
}

async fn create_key(state: &AppState) -> String {
    let key = crate::security::generate_api_key();
    sqlx::query(
        "INSERT INTO api_keys (name, key_hash, key_prefix, created_at) VALUES (?, ?, ?, ?)",
    )
    .bind("test")
    .bind(crate::security::hash_token(&key))
    .bind("prefix")
    .bind(1i64)
    .execute(&state.db)
    .await
    .unwrap();
    key
}

fn multipart_body(
    boundary: &str,
    extra: &[(&str, &str)],
    filename: &str,
    content: &[u8],
) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in extra {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

fn upload_request_with(
    boundary: &str,
    extra: &[(&str, &str)],
    filename: &str,
    content: &[u8],
    key: Option<&str>,
) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri("/upload?format=json")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart_body(
            boundary, extra, filename, content,
        )))
        .unwrap();
    if let Some(key) = key {
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {key}").parse().unwrap(),
        );
    }
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    request
}

fn upload_request(boundary: &str, extra: &[(&str, &str)], key: &str) -> Request<Body> {
    upload_request_with(boundary, extra, "test.png", PNG, Some(key))
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

async fn call(app: &Router, request: Request<Body>) -> Reply {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

async fn upload(app: &Router, key: &str) -> Reply {
    call(app, upload_request("boundary-upload", &[], key)).await
}

#[tokio::test]
async fn upload_get_delete_and_dedup() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let reply = upload(&app, &key).await;
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "upload failed: {:?}",
        reply.json()
    );
    let json = reply.json();
    let id = json["id"].as_str().unwrap().to_string();
    let token = json["delete_token"].as_str().unwrap().to_string();
    assert_eq!(json["mime"], "image/png");
    assert_eq!(json["url"], format!("http://files.test/{id}.png"));
    assert_eq!(reply.headers["x-deduplicated"], "false");

    let request = Request::builder()
        .uri(format!("/{id}.png"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE].to_str().unwrap(),
        "image/png"
    );
    assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], PNG);

    // Same content, same uploader: deduplicated URL and no new delete token.
    let dedup = upload(&app, &key).await;
    assert_eq!(dedup.status, StatusCode::OK);
    assert_eq!(dedup.json()["id"], id);
    assert_eq!(dedup.json()["deduplicated"], true);
    assert!(dedup.json()["delete_token"].is_null());

    // Wrong token is rejected.
    let request = Request::builder()
        .method("DELETE")
        .uri(format!("/{id}"))
        .header(header::AUTHORIZATION, "Bearer wrong-token")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let request = Request::builder()
        .method("DELETE")
        .uri(format!("/{id}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let request = Request::builder()
        .uri(format!("/{id}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn upload_requires_api_key() {
    let (state, _dir) = test_state().await;
    let app = crate::routes::router(state.clone());

    let request = Request::builder()
        .method("POST")
        .uri("/upload?format=json")
        .header(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=boundary-no-key",
        )
        .body(Body::from(multipart_body(
            "boundary-no-key",
            &[],
            "test.png",
            PNG,
        )))
        .unwrap();
    let reply = call(&app, with_connect_info(request)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

fn with_connect_info(request: Request<Body>) -> Request<Body> {
    let mut request = request;
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    request
}

#[tokio::test]
async fn revoked_api_key_is_rejected() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    sqlx::query("UPDATE api_keys SET revoked_at = 1")
        .execute(&state.db)
        .await
        .unwrap();
    let app = crate::routes::router(state.clone());

    assert_eq!(upload(&app, &key).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn dedup_is_per_uploader() {
    let (state, _dir) = test_state().await;
    let key_a = create_key(&state).await;
    let key_b = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let first = upload(&app, &key_a).await;
    assert_eq!(first.status, StatusCode::OK);
    let second = upload(&app, &key_b).await;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second.json()["deduplicated"], false);
    assert_ne!(first.json()["id"], second.json()["id"]);
}

#[tokio::test]
async fn derives_public_url_from_request() {
    let (state, _dir) = test_state_with(|cfg| {
        cfg.server.api_public_url = "auto".into();
        cfg.server.files_public_url = "auto".into();
        cfg.server.trusted_proxies = vec!["127.0.0.1/32".into()];
    })
    .await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let mut request = upload_request("boundary-auto", &[], &key);
    request
        .headers_mut()
        .insert(header::HOST, "imgo.example.com".parse().unwrap());
    // What Cloudflare sends to the tunnel origin.
    request
        .headers_mut()
        .insert("x-forwarded-proto", "https".parse().unwrap());

    let reply = call(&app, request).await;
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "upload failed: {:?}",
        reply.json()
    );
    let id = reply.json()["id"].as_str().unwrap().to_string();
    assert_eq!(
        reply.json()["url"],
        format!("https://imgo.example.com/{id}.png")
    );

    // The landing page uses the same derived origin in its examples.
    let request = Request::builder()
        .uri("/")
        .header(header::HOST, "imgo.example.com")
        .header("x-forwarded-proto", "https")
        .body(Body::empty())
        .unwrap();
    let page = String::from_utf8(call(&app, with_connect_info(request)).await.body).unwrap();
    assert!(page.contains("https://imgo.example.com/upload"));
}

#[tokio::test]
async fn auto_url_ignores_untrusted_host() {
    let (state, _dir) = test_state_with(|cfg| {
        cfg.server.api_public_url = "auto".into();
        cfg.server.files_public_url = "auto".into();
        cfg.server.allowed_hosts = vec!["imgo.example.com".into()];
    })
    .await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let mut request = upload_request("boundary-evil", &[], &key);
    request
        .headers_mut()
        .insert(header::HOST, "evil.example.net".parse().unwrap());

    let reply = call(&app, request).await;
    assert_eq!(reply.status, StatusCode::OK);
    let id = reply.json()["id"].as_str().unwrap().to_string();
    // Host not allowlisted: relative URL instead of echoing the attacker host.
    assert_eq!(reply.json()["url"], format!("/{id}.png"));
}

#[tokio::test]
async fn dedup_restores_missing_or_truncated_blob() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let first = upload(&app, &key).await;
    assert_eq!(first.status, StatusCode::OK);
    let id = first.json()["id"].as_str().unwrap().to_string();
    let sha: String = sqlx::query_scalar("SELECT sha256 FROM files WHERE id = ?")
        .bind(&id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    let blob = state.storage.blob_path(&sha);

    // Missing blob: the URL fails, and an identical upload restores it.
    std::fs::remove_file(&blob).unwrap();
    let request = Request::builder()
        .uri(format!("/{id}.png"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&app, request).await.status, StatusCode::NOT_FOUND);

    let healed = upload(&app, &key).await;
    assert_eq!(healed.status, StatusCode::OK);
    assert_eq!(healed.json()["id"], id);
    assert_eq!(healed.json()["deduplicated"], true);
    assert_eq!(
        tokio::fs::metadata(&blob).await.unwrap().len(),
        PNG.len() as u64
    );

    let request = Request::builder()
        .uri(format!("/{id}.png"))
        .body(Body::empty())
        .unwrap();
    let served = call(&app, request).await;
    assert_eq!(served.status, StatusCode::OK);
    assert_eq!(served.body.as_slice(), PNG);

    // Truncated blob: the same upload replaces it with the full content.
    std::fs::write(&blob, b"x").unwrap();
    let healed_again = upload(&app, &key).await;
    assert_eq!(healed_again.status, StatusCode::OK);
    assert_eq!(healed_again.json()["deduplicated"], true);
    assert_eq!(
        tokio::fs::metadata(&blob).await.unwrap().len(),
        PNG.len() as u64
    );

    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files WHERE sha256 = ?")
        .bind(&sha)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn delete_accepts_token_alongside_api_key() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let reply = upload(&app, &key).await;
    let id = reply.json()["id"].as_str().unwrap().to_string();
    let token = reply.json()["delete_token"].as_str().unwrap().to_string();

    let request = Request::builder()
        .method("DELETE")
        .uri(format!("/{id}"))
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header("x-delete-token", &token)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn expiry_and_cleanup() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let reply = upload_request("boundary-expiry", &[("expires", "1h")], &key);
    let json = call(&app, reply).await.json();
    let id = json["id"].as_str().unwrap().to_string();

    sqlx::query("UPDATE files SET expires_at = 0 WHERE id = ?")
        .bind(&id)
        .execute(&state.db)
        .await
        .unwrap();

    let request = Request::builder()
        .uri(format!("/{id}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::GONE);

    let stats = crate::cleanup::cleanup_once(&state).await.unwrap();
    assert!(stats.expired_files >= 1);
    assert!(stats.removed_blobs >= 1);

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files WHERE id = ?")
        .bind(&id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn rejects_invalid_mime_and_expiry() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let text = upload_request_with(
        "boundary-text",
        &[],
        "notes.txt",
        b"not an image",
        Some(&key),
    );
    assert_eq!(
        call(&app, text).await.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    let bad_expiry = upload_request("boundary-expiry", &[("expires", "2h")], &key);
    assert_eq!(call(&app, bad_expiry).await.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejects_oversized_upload() {
    let (state, _dir) = test_state_with(|cfg| {
        cfg.server.max_upload_bytes = 16;
    })
    .await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    assert_eq!(
        upload(&app, &key).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn enforces_per_uploader_quota() {
    let (state, _dir) = test_state_with(|cfg| {
        cfg.limits.max_files_per_uploader = 1;
        cfg.dedup.mode = crate::config::DedupMode::Off;
    })
    .await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    assert_eq!(upload(&app, &key).await.status, StatusCode::OK);
    assert_eq!(
        upload(&app, &key).await.status,
        StatusCode::INSUFFICIENT_STORAGE
    );
}

#[tokio::test]
async fn conditional_get_returns_304() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let reply = upload(&app, &key).await;
    let id = reply.json()["id"].as_str().unwrap().to_string();

    let request = Request::builder()
        .uri(format!("/{id}.png"))
        .body(Body::empty())
        .unwrap();
    let first = call(&app, request).await;
    assert_eq!(first.status, StatusCode::OK);
    let etag = first.headers[header::ETAG].to_str().unwrap().to_string();

    let request = Request::builder()
        .uri(format!("/{id}.png"))
        .header(header::IF_NONE_MATCH, etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&app, request).await.status, StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn rate_limit_returns_429_with_retry_after() {
    let (state, _dir) = test_state_with(|cfg| {
        cfg.rate_limit.upload_per_minute = 1;
        cfg.rate_limit.upload_burst = 1;
        cfg.dedup.mode = crate::config::DedupMode::Off;
    })
    .await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    assert_eq!(upload(&app, &key).await.status, StatusCode::OK);
    let reply = upload(&app, &key).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(reply.headers.contains_key(header::RETRY_AFTER));
    assert_eq!(reply.json()["error"]["code"], "too_many_requests");
}

#[tokio::test]
async fn privacy_strips_metadata_and_filename_by_default() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let dirty = png_with_text(b"Comment\0secret");
    let request = upload_request_with(
        "boundary-privacy",
        &[],
        "secret-name.png",
        &dirty,
        Some(&key),
    );
    let reply = call(&app, request).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.json());
    let id = reply.json()["id"].as_str().unwrap().to_string();

    let stored: Option<String> = sqlx::query_scalar("SELECT original_name FROM files WHERE id = ?")
        .bind(&id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert!(stored.is_none());

    let request = Request::builder()
        .uri(format!("/{id}.png"))
        .body(Body::empty())
        .unwrap();
    let served = call(&app, request).await;
    assert_eq!(served.status, StatusCode::OK);
    assert_eq!(served.body, PNG);
    assert_eq!(
        served.headers[header::CONTENT_DISPOSITION],
        format!("inline; filename=\"{id}.png\"")
    );

    // Different metadata with the same pixels cleans to the same bytes, so
    // the second upload is deduplicated.
    let other = png_with_text(b"Other\0more");
    let request = upload_request_with("boundary-privacy-2", &[], "other.png", &other, Some(&key));
    let again = call(&app, request).await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.json()["id"], id);
    assert_eq!(again.json()["deduplicated"], true);
}

#[tokio::test]
async fn privacy_can_be_disabled_per_upload() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let dirty = png_with_text(b"Comment\0secret");
    let request = upload_request_with(
        "boundary-privacy-off",
        &[("privacy", "0")],
        "keep.png",
        &dirty,
        Some(&key),
    );
    let reply = call(&app, request).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.json());
    let id = reply.json()["id"].as_str().unwrap().to_string();

    let stored: Option<String> = sqlx::query_scalar("SELECT original_name FROM files WHERE id = ?")
        .bind(&id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(stored.as_deref(), Some("keep.png"));

    let request = Request::builder()
        .uri(format!("/{id}.png"))
        .body(Body::empty())
        .unwrap();
    let served = call(&app, request).await;
    assert_eq!(served.status, StatusCode::OK);
    assert_eq!(served.body, dirty);
    assert_eq!(
        served.headers[header::CONTENT_DISPOSITION],
        "inline; filename=\"keep.png\""
    );
}

#[tokio::test]
async fn privacy_rejects_invalid_values() {
    let (state, _dir) = test_state().await;
    let key = create_key(&state).await;
    let app = crate::routes::router(state.clone());

    let request = upload_request_with(
        "boundary-privacy-bad",
        &[("privacy", "maybe")],
        "test.png",
        PNG,
        Some(&key),
    );
    let reply = call(&app, request).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"]["code"], "bad_request");
}

#[tokio::test]
async fn landing_page_renders_upload_ui() {
    let (state, _dir) = test_state().await;
    let app = crate::routes::router(state);

    let request = Request::builder().uri("/").body(Body::empty()).unwrap();
    let page = String::from_utf8(call(&app, with_connect_info(request)).await.body).unwrap();
    assert!(!page.contains("{{"));
    assert!(page.contains("id=\"selected-state\""));
    assert!(page.contains("id=\"file-name\""));
    assert!(page.contains("id=\"privacy\" checked"));
    assert!(page.contains("Number('20000000')"));
    assert!(page.contains("id=\"tab-upload\""));
    assert!(page.contains("id=\"tab-delete\""));
    assert!(page.contains("id=\"delete-form\""));
    assert!(page.contains("id=\"delete-url\""));
    assert!(page.contains("id=\"delete-token-input\""));
    assert!(page.contains("id=\"expiry-menu\""));
    assert!(page.contains("id=\"api-toggle\""));
}

#[tokio::test]
async fn landing_privacy_checkbox_follows_config() {
    let (state, _dir) = test_state_with(|cfg| cfg.upload.privacy = false).await;
    let app = crate::routes::router(state);

    let request = Request::builder().uri("/").body(Body::empty()).unwrap();
    let page = String::from_utf8(call(&app, with_connect_info(request)).await.body).unwrap();
    assert!(!page.contains("id=\"privacy\" checked"));
    assert!(page.contains("id=\"privacy\">"));
}
