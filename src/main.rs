#[cfg(test)]
mod api_tests;
mod cleanup;
mod config;
mod db;
mod error;
mod image;
mod metadata;
mod models;
mod ratelimit;
mod routes;
mod security;
mod state;
mod storage;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use config::Config;
use models::ApiKeyRow;
use sqlx::SqlitePool;
use state::AppState;

#[derive(Debug, Parser)]
#[command(name = "imgo", version, about = "Minimal image hosting API")]
struct Cli {
    /// Path to the TOML configuration file. When omitted, `./config.toml` is
    /// loaded if it exists; otherwise built-in defaults and IMGO__ environment
    /// overrides are used.
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP server (default when no subcommand is given).
    Serve,
    /// Manage API keys.
    Keys {
        #[command(subcommand)]
        command: KeysCommand,
    },
    /// Remove expired files and orphaned blobs once, then exit.
    Gc,
    /// Validate and print the parsed configuration.
    Check,
}

#[derive(Debug, Subcommand)]
enum KeysCommand {
    /// Create a new API key. The key is printed only once.
    Create {
        #[arg(long)]
        name: String,
    },
    /// List API keys (hashes are never shown).
    List,
    /// Revoke an API key by its numeric id.
    Revoke { id: i64 },
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    init_tracing();

    let cli = Cli::parse();
    let config_path = cli
        .config
        .clone()
        .unwrap_or_else(|| PathBuf::from("config.toml"));
    let cfg = Config::load(&config_path, cli.config.is_some())?;
    cfg.validate()?;
    let config_source = if config_path.exists() {
        config_path.display().to_string()
    } else {
        "built-in defaults".to_string()
    };

    let command = cli.command.unwrap_or(Command::Serve);
    if matches!(&command, Command::Check) {
        println!("{cfg:#?}");
        return Ok(());
    }

    let pool = db::init(&cfg.database).await?;

    match command {
        Command::Serve => serve(cfg, pool, config_source).await,
        Command::Keys { command } => keys(pool, command).await,
        Command::Gc => {
            let state = AppState::new(cfg, pool)?;
            state.storage.ensure_dirs().await?;
            let stats = cleanup::cleanup_once(&state).await?;
            println!("{stats:#?}");
            Ok(())
        }
        Command::Check => unreachable!(),
    }
}

async fn log_startup(state: &AppState, config_source: &str, address: SocketAddr) {
    let cfg = &state.cfg;
    let active_keys: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM api_keys WHERE revoked_at IS NULL")
            .fetch_one(&state.db)
            .await
            .unwrap_or(-1);

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        config = %config_source,
        "starting imgo"
    );
    tracing::info!(
        %address,
        api = %cfg.server.api_public_url,
        files = %cfg.server.files_public_url,
        "listening; uploads require an API key"
    );
    tracing::info!(
        max_upload = %format_bytes(cfg.server.max_upload_bytes),
        default_expiry = %cfg.upload.default_expiry,
        allowed_expiries = %cfg.upload.allowed_expiries.join(","),
        allow_svg = cfg.upload.allow_svg,
        "upload settings"
    );
    tracing::info!(
        blobs = %cfg.storage.blobs_dir.display(),
        tmp = %cfg.storage.tmp_dir.display(),
        database = %cfg.database.url,
        dedup = dedup_mode_name(cfg.dedup.mode),
        fsync = cfg.storage.fsync,
        "storage"
    );
    tracing::info!(
        client_ip_source = client_ip_source_name(cfg.server.client_ip_source),
        trusted_proxies = ?cfg.server.trusted_proxies,
        rate_limit_per_minute = cfg.rate_limit.upload_per_minute,
        burst = cfg.rate_limit.upload_burst,
        cleanup_interval_secs = cfg.retention.cleanup_interval_secs,
        max_bytes_per_uploader = cfg.limits.max_bytes_per_uploader,
        max_files_per_uploader = cfg.limits.max_files_per_uploader,
        active_api_keys = active_keys,
        log_client_ip = cfg.logging.log_client_ip,
        ui = cfg.ui.enabled,
        "runtime"
    );

    if active_keys == 0 {
        tracing::warn!(
            "no active API keys exist yet; create one with `imgo keys create --name <name>`"
        );
    }
    for (name, url) in [
        ("server.api_public_url", &cfg.server.api_public_url),
        ("server.files_public_url", &cfg.server.files_public_url),
    ] {
        if url.contains("example.com") {
            tracing::warn!(
                "{name} still points at the placeholder {url}; \
                 returned image URLs and the landing page links will be wrong"
            );
        }
    }
}

fn dedup_mode_name(mode: config::DedupMode) -> &'static str {
    match mode {
        config::DedupMode::Off => "off",
        config::DedupMode::PerUploader => "per_uploader",
        config::DedupMode::Global => "global",
    }
}

fn client_ip_source_name(source: config::ClientIpSource) -> &'static str {
    match source {
        config::ClientIpSource::Direct => "direct",
        config::ClientIpSource::Cloudflare => "cloudflare",
        config::ClientIpSource::XForwardedFor => "x_forwarded_for",
    }
}

fn format_bytes(bytes: usize) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    format!("{:.1} MiB", bytes as f64 / MIB)
}

async fn serve(cfg: Config, pool: SqlitePool, config_source: String) -> anyhow::Result<()> {
    let state = AppState::new(cfg, pool)?;
    state.storage.ensure_dirs().await?;

    let bind = state.cfg.server.bind.clone();
    let cleanup_task = tokio::spawn(cleanup::run(state.clone()));

    let app = routes::router(state.clone());
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("failed to bind {bind}"))?;
    let address = listener.local_addr()?;
    log_startup(&state, &config_source, address).await;

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    cleanup_task.abort();
    Ok(())
}

async fn keys(pool: SqlitePool, command: KeysCommand) -> anyhow::Result<()> {
    match command {
        KeysCommand::Create { name } => {
            let key = security::generate_api_key();
            let hash = security::hash_token(&key);
            let prefix: String = key.chars().take(14).collect();
            let now = Utc::now().timestamp();
            sqlx::query(
                "INSERT INTO api_keys (name, key_hash, key_prefix, created_at)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&name)
            .bind(&hash)
            .bind(&prefix)
            .bind(now)
            .execute(&pool)
            .await?;

            println!("{key}");
            eprintln!("API key created. Store it now: it will not be shown again.");
        }
        KeysCommand::List => {
            let rows: Vec<ApiKeyRow> = sqlx::query_as(
                "SELECT id, name, key_prefix, created_at, last_used_at, revoked_at
                 FROM api_keys ORDER BY id",
            )
            .fetch_all(&pool)
            .await?;

            if rows.is_empty() {
                println!("no API keys yet");
                return Ok(());
            }

            println!(
                "{:>4}  {:<24} {:<16} {:<20} {:<20} status",
                "id", "name", "prefix", "created", "last used"
            );
            for row in rows {
                let status = if row.revoked_at.is_some() {
                    "revoked"
                } else {
                    "active"
                };
                println!(
                    "{:>4}  {:<24} {:<16} {:<20} {:<20} {}",
                    row.id,
                    row.name,
                    row.key_prefix,
                    format_timestamp(row.created_at),
                    row.last_used_at
                        .map(format_timestamp)
                        .unwrap_or_else(|| "-".to_string()),
                    status
                );
            }
        }
        KeysCommand::Revoke { id } => {
            let result = sqlx::query(
                "UPDATE api_keys SET revoked_at = ?
                 WHERE id = ? AND revoked_at IS NULL",
            )
            .bind(Utc::now().timestamp())
            .bind(id)
            .execute(&pool)
            .await?;
            if result.rows_affected() == 0 {
                anyhow::bail!("no active API key with id {id}");
            }
            println!("revoked API key {id}");
        }
    }
    Ok(())
}

fn format_timestamp(timestamp: i64) -> String {
    DateTime::<Utc>::from_timestamp(timestamp, 0)
        .map(|date| date.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| timestamp.to_string())
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        // Logs go to stderr so CLI output (keys, check, gc) stays clean.
        .with_writer(std::io::stderr)
        .init();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutting down");
}
