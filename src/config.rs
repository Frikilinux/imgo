use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use ipnet::IpNet;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: ServerConfig,
    pub storage: StorageConfig,
    pub database: DatabaseConfig,
    pub upload: UploadConfig,
    pub dedup: DedupConfig,
    pub rate_limit: RateLimitConfig,
    pub retention: RetentionConfig,
    pub limits: LimitsConfig,
    pub logging: LoggingConfig,
    pub ui: UiConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub bind: String,
    /// Public URL for the API, or `"auto"` to derive it from each request.
    pub api_public_url: String,
    /// Public URL returned for images, or `"auto"` to derive it per request.
    pub files_public_url: String,
    /// Hosts accepted when deriving public URLs. Empty accepts any `Host`.
    pub allowed_hosts: Vec<String>,
    pub max_upload_bytes: usize,
    pub request_timeout_secs: u64,
    pub client_ip_source: ClientIpSource,
    pub trusted_proxies: Vec<String>,
    pub cors_origins: Vec<String>,
}

/// Sentinel accepted by `api_public_url` / `files_public_url`.
pub const AUTO_URL: &str = "auto";

/// Returns whether a configured public URL asks to be derived per request.
pub fn is_auto_url(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case(AUTO_URL)
}

/// Normalizes a configured public URL: `"auto"` stays `"auto"`, a bare
/// hostname gets an `https://` scheme, and trailing slashes are removed.
fn normalize_public_url(value: &str) -> String {
    let value = value.trim();
    if is_auto_url(value) {
        return AUTO_URL.to_string();
    }
    let with_scheme = if value.starts_with("http://") || value.starts_with("https://") {
        value.to_string()
    } else {
        format!("https://{value}")
    };
    with_scheme.trim_end_matches('/').to_string()
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8080".into(),
            api_public_url: AUTO_URL.into(),
            files_public_url: AUTO_URL.into(),
            allowed_hosts: Vec::new(),
            max_upload_bytes: 20_000_000,
            request_timeout_secs: 120,
            client_ip_source: ClientIpSource::Direct,
            trusted_proxies: Vec::new(),
            cors_origins: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
pub enum ClientIpSource {
    #[serde(rename = "cloudflare")]
    Cloudflare,
    #[serde(rename = "x_forwarded_for")]
    XForwardedFor,
    #[serde(rename = "direct")]
    #[default]
    Direct,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    pub dir: PathBuf,
    pub blobs_dir: PathBuf,
    pub tmp_dir: PathBuf,
    /// Call `fsync` on uploaded blobs before committing their metadata.
    pub fsync: bool,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            dir: PathBuf::from("data"),
            blobs_dir: PathBuf::from("data/blobs"),
            tmp_dir: PathBuf::from("data/tmp"),
            fsync: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DatabaseConfig {
    pub url: String,
    pub max_connections: u32,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: "sqlite://data/imgo.db?mode=rwc".into(),
            max_connections: 5,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UploadConfig {
    pub allowed_mime: Vec<String>,
    pub allow_svg: bool,
    pub default_expiry: String,
    pub allowed_expiries: Vec<String>,
    pub allow_no_expiry: bool,
    /// Strip image metadata and drop the original filename on upload.
    pub privacy: bool,
    /// `allowed_expiries` parsed to seconds, filled by [`Config::normalize`].
    #[serde(skip)]
    pub allowed_expiry_secs: Vec<i64>,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            allowed_mime: vec![
                "image/png".into(),
                "image/jpeg".into(),
                "image/gif".into(),
                "image/webp".into(),
                "image/avif".into(),
            ],
            allow_svg: false,
            default_expiry: "30d".into(),
            allowed_expiries: vec![
                "1h".into(),
                "1d".into(),
                "7d".into(),
                "30d".into(),
                "365d".into(),
            ],
            allow_no_expiry: false,
            privacy: true,
            allowed_expiry_secs: Vec::new(),
        }
    }
}

impl UploadConfig {
    fn parse_allowed_expiries(&self) -> Vec<i64> {
        self.allowed_expiries
            .iter()
            .filter_map(|duration| parse_duration(duration).ok())
            .collect()
    }

    /// Returns the absolute unix timestamp at which the upload expires.
    /// `Ok(None)` means the file never expires.
    pub fn resolve_expiry(&self, requested: Option<&str>) -> Result<Option<i64>> {
        let spec = requested
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.default_expiry.trim());

        if spec.eq_ignore_ascii_case("never") || spec == "0" {
            if self.allow_no_expiry {
                return Ok(None);
            }
            bail!("non-expiring uploads are disabled");
        }

        let secs = parse_duration(spec)?;
        let parsed;
        let allowed: &[i64] = if self.allowed_expiry_secs.is_empty() {
            parsed = self.parse_allowed_expiries();
            &parsed
        } else {
            &self.allowed_expiry_secs
        };
        if !allowed.contains(&secs) {
            bail!(
                "expiry '{}' is not allowed; allowed values: {}",
                spec,
                self.allowed_expiries.join(", ")
            );
        }
        let expires_at = chrono::Utc::now()
            .timestamp()
            .checked_add(secs)
            .context("expiry is out of range")?;
        Ok(Some(expires_at))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DedupConfig {
    pub mode: DedupMode,
}

impl Default for DedupConfig {
    fn default() -> Self {
        Self {
            mode: DedupMode::PerUploader,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
pub enum DedupMode {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "per_uploader")]
    #[default]
    PerUploader,
    #[serde(rename = "global")]
    Global,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RateLimitConfig {
    pub upload_per_minute: u32,
    pub upload_burst: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            upload_per_minute: 10,
            upload_burst: 5,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionConfig {
    pub cleanup_interval_secs: u64,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            cleanup_interval_secs: 600,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    /// Maximum total bytes stored per API key. Zero disables the quota.
    pub max_bytes_per_uploader: u64,
    /// Maximum number of files stored per API key. Zero disables the quota.
    pub max_files_per_uploader: u32,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_bytes_per_uploader: 1024 * 1024 * 1024,
            max_files_per_uploader: 1000,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoggingConfig {
    /// Include the resolved client IP in access logs.
    pub log_client_ip: bool,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            log_client_ip: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    pub enabled: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Environment source: `IMGO__SECTION__KEY` overrides the file. Scalar values
/// keep their type (numbers, booleans, enum names); the list options accept
/// comma-separated values. Empty variables are treated as unset.
fn environment_source() -> config::Environment {
    config::Environment::with_prefix("IMGO")
        .separator("__")
        .try_parsing(true)
        .ignore_empty(true)
        .list_separator(",")
        .with_list_parse_key("server.trusted_proxies")
        .with_list_parse_key("server.cors_origins")
        .with_list_parse_key("server.allowed_hosts")
        .with_list_parse_key("upload.allowed_mime")
        .with_list_parse_key("upload.allowed_expiries")
}

impl Config {
    pub fn load(path: &Path, required: bool) -> Result<Self> {
        let exists = path.exists();
        if !exists && required {
            bail!(
                "config file not found: {} (copy config.toml.example to config.toml, \
                 or omit --config to use the built-in defaults)",
                path.display()
            );
        }
        if !exists {
            tracing::warn!(
                path = %path.display(),
                "configuration file not found; using built-in defaults and IMGO__ environment overrides"
            );
        }

        let mut builder = config::Config::builder();
        if exists {
            builder = builder.add_source(config::File::from(path));
        }
        let settings = builder
            .add_source(environment_source())
            .build()
            .with_context(|| format!("failed to read config {}", path.display()))?;

        let mut config: Self = settings
            .try_deserialize()
            .context("invalid configuration file")?;
        config.normalize();
        config.resolve_paths(path);
        Ok(config)
    }

    pub fn normalize(&mut self) {
        for url in [
            &mut self.server.api_public_url,
            &mut self.server.files_public_url,
        ] {
            *url = normalize_public_url(url);
        }
        // Comma-separated environment values may contain spaces around items.
        for list in [
            &mut self.server.trusted_proxies,
            &mut self.server.cors_origins,
            &mut self.upload.allowed_mime,
            &mut self.upload.allowed_expiries,
        ] {
            for value in list.iter_mut() {
                *value = value.trim().to_string();
            }
            list.retain(|value| !value.is_empty());
        }
        self.server.allowed_hosts = self
            .server
            .allowed_hosts
            .iter()
            .map(|host| host.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect();
        self.upload.allowed_expiry_secs = self.upload.parse_allowed_expiries();
    }

    /// Resolves relative storage paths and SQLite URLs against the directory
    /// that contains the configuration file, so the server behaves the same
    /// regardless of the process working directory.
    pub fn resolve_paths(&mut self, config_path: &Path) {
        let base = absolute_parent(config_path);
        for path in [
            &mut self.storage.dir,
            &mut self.storage.blobs_dir,
            &mut self.storage.tmp_dir,
        ] {
            if path.is_relative() {
                *path = base.join(&*path);
            }
        }
        self.database.url = resolve_sqlite_url(&self.database.url, &base);
    }

    pub fn validate(&self) -> Result<()> {
        if self.server.bind.trim().is_empty() {
            bail!("server.bind must not be empty");
        }
        if self.server.max_upload_bytes == 0 {
            bail!("server.max_upload_bytes must be greater than zero");
        }
        for (name, url) in [
            ("server.api_public_url", &self.server.api_public_url),
            ("server.files_public_url", &self.server.files_public_url),
        ] {
            if is_auto_url(url) {
                continue;
            }
            let host = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"));
            match host {
                Some(host)
                    if !host.is_empty()
                        && !host.starts_with('/')
                        && !host.chars().any(char::is_whitespace) => {}
                _ => bail!(
                    "{name} must look like https://example.com (or just example.com) or be \"auto\""
                ),
            }
        }
        for host in &self.server.allowed_hosts {
            if host.contains('/') || host.contains(' ') {
                bail!("server.allowed_hosts entry '{host}' is not a hostname");
            }
        }
        if self.server.request_timeout_secs == 0 {
            bail!("server.request_timeout_secs must be greater than zero");
        }
        if self.database.max_connections == 0 {
            bail!("database.max_connections must be greater than zero");
        }
        if self.upload.allowed_mime.is_empty() {
            bail!("upload.allowed_mime must not be empty");
        }
        for mime in &self.upload.allowed_mime {
            if !mime.starts_with("image/") {
                bail!("upload.allowed_mime entry '{mime}' is not an image/* type");
            }
        }
        if self.upload.allowed_expiries.is_empty() {
            bail!("upload.allowed_expiries must not be empty");
        }
        for value in &self.upload.allowed_expiries {
            parse_duration(value)
                .with_context(|| format!("invalid value in upload.allowed_expiries: '{value}'"))?;
        }
        let default_secs = parse_duration(&self.upload.default_expiry).with_context(|| {
            format!(
                "invalid upload.default_expiry '{}'",
                self.upload.default_expiry
            )
        })?;
        if default_secs == 0 {
            if !self.upload.allow_no_expiry {
                bail!(
                    "upload.default_expiry cannot be 'never' unless upload.allow_no_expiry is true"
                );
            }
        } else if !self.upload.parse_allowed_expiries().contains(&default_secs) {
            bail!(
                "upload.default_expiry '{}' must also appear in upload.allowed_expiries",
                self.upload.default_expiry
            );
        }
        if self.rate_limit.upload_per_minute > 0 && self.rate_limit.upload_burst == 0 {
            bail!("rate_limit.upload_burst must be greater than zero");
        }
        for proxy in &self.server.trusted_proxies {
            parse_cidr(proxy)
                .with_context(|| format!("invalid entry in server.trusted_proxies: '{proxy}'"))?;
        }
        if self.server.client_ip_source == ClientIpSource::Cloudflare
            && self.server.trusted_proxies.is_empty()
        {
            tracing::warn!(
                "client_ip_source = \"cloudflare\" but trusted_proxies is empty; \
                 CF-Connecting-IP will NOT be trusted. Behind a local proxy add its IP/CIDR."
            );
        }
        Ok(())
    }

    pub fn trusted_proxy_nets(&self) -> Result<Vec<IpNet>> {
        self.server
            .trusted_proxies
            .iter()
            .map(|proxy| parse_cidr(proxy))
            .collect()
    }
}

/// Parses durations like `30s`, `15m`, `12h`, `30d`, `2w`.
/// `never` (and `0`) parse as `0` seconds, meaning no expiry.
pub fn parse_duration(input: &str) -> Result<i64> {
    let s = input.trim();
    if s.eq_ignore_ascii_case("never") || s == "0" {
        return Ok(0);
    }
    if s.is_empty() {
        bail!("empty duration");
    }

    let mut chars = s.char_indices();
    let (unit_idx, unit) = chars.next_back().context("empty duration")?;
    let number = s[..unit_idx]
        .trim()
        .parse::<i64>()
        .context("duration has no number")?;
    if number <= 0 {
        bail!("duration must be positive");
    }
    let multiplier: i64 = match unit {
        's' => 1,
        'm' => 60,
        'h' => 60 * 60,
        'd' => 24 * 60 * 60,
        'w' => 7 * 24 * 60 * 60,
        _ => bail!("unknown duration unit '{unit}' (use s, m, h, d or w)"),
    };
    number
        .checked_mul(multiplier)
        .context("duration is too large")
}

pub fn parse_cidr(input: &str) -> Result<IpNet> {
    let s = input.trim();
    if s.contains('/') {
        Ok(s.parse::<IpNet>()?)
    } else {
        Ok(s.parse::<std::net::IpAddr>()?.into())
    }
}

fn absolute_parent(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    absolute
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn resolve_sqlite_url(url: &str, base: &Path) -> String {
    let Some(rest) = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))
    else {
        return url.to_string();
    };
    let (raw_path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    if raw_path.is_empty() || raw_path == ":memory:" || Path::new(raw_path).is_absolute() {
        return url.to_string();
    }

    let absolute = base.join(raw_path);
    let mut resolved = format!("sqlite://{}", absolute.display());
    if let Some(query) = query {
        resolved.push('?');
        resolved.push_str(query);
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_public_urls() {
        assert_eq!(
            normalize_public_url("imgo.example.com"),
            "https://imgo.example.com"
        );
        assert_eq!(
            normalize_public_url("https://imgo.example.com/"),
            "https://imgo.example.com"
        );
        assert_eq!(
            normalize_public_url("http://127.0.0.1:8080/"),
            "http://127.0.0.1:8080"
        );
        assert_eq!(normalize_public_url("auto"), "auto");
        assert_eq!(normalize_public_url("AUTO"), "auto");
        assert_eq!(
            normalize_public_url("imgo.example.com/"),
            "https://imgo.example.com"
        );
    }

    #[test]
    fn rejects_invalid_public_urls() {
        let mut cfg = Config::default();
        cfg.server.api_public_url = "https://".into();
        assert!(cfg.validate().is_err());

        cfg.server.api_public_url = "https://bad host".into();
        assert!(cfg.validate().is_err());

        cfg.server.api_public_url = "imgo.example.com".into();
        cfg.normalize();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn parses_lists_from_environment() {
        let mut env = std::collections::HashMap::new();
        for (key, value) in [
            (
                "IMGO__SERVER__TRUSTED_PROXIES",
                "127.0.0.1/32, ::1/128 ,172.18.0.0/16",
            ),
            (
                "IMGO__SERVER__CORS_ORIGINS",
                "https://a.example,https://b.example",
            ),
            (
                "IMGO__SERVER__ALLOWED_HOSTS",
                "ImGo.Example.com., other.example",
            ),
            ("IMGO__UPLOAD__ALLOWED_MIME", "image/png, image/jpeg"),
            ("IMGO__UPLOAD__ALLOWED_EXPIRIES", "1h,7d,30d"),
            ("IMGO__STORAGE__FSYNC", "false"),
            ("IMGO__DEDUP__MODE", "global"),
            ("IMGO__UPLOAD__PRIVACY", "false"),
        ] {
            env.insert(key.to_string(), value.to_string());
        }

        let settings = config::Config::builder()
            .add_source(environment_source().source(Some(env)))
            .build()
            .unwrap();
        let mut cfg: Config = settings.try_deserialize().unwrap();
        cfg.normalize();
        cfg.validate().unwrap();

        assert_eq!(
            cfg.server.trusted_proxies,
            ["127.0.0.1/32", "::1/128", "172.18.0.0/16"]
        );
        assert_eq!(
            cfg.server.cors_origins,
            ["https://a.example", "https://b.example"]
        );
        assert_eq!(
            cfg.server.allowed_hosts,
            ["imgo.example.com", "other.example"]
        );
        assert_eq!(cfg.upload.allowed_mime, ["image/png", "image/jpeg"]);
        assert_eq!(cfg.upload.allowed_expiries, ["1h", "7d", "30d"]);
        assert!(!cfg.storage.fsync);
        assert_eq!(cfg.dedup.mode, DedupMode::Global);
        assert!(!cfg.upload.privacy);
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("1h").unwrap(), 3600);
        assert_eq!(parse_duration("7d").unwrap(), 7 * 86400);
        assert_eq!(parse_duration("2w").unwrap(), 14 * 86400);
        assert_eq!(parse_duration("never").unwrap(), 0);
        assert!(parse_duration("1y").is_err());
        assert!(parse_duration("abc").is_err());
    }

    #[test]
    fn rejects_overflowing_durations() {
        assert!(parse_duration("999999999999999999w").is_err());
        assert!(parse_duration("9223372036854775807s").is_ok());
    }

    #[test]
    fn parses_cidrs() {
        assert!(parse_cidr("127.0.0.1").is_ok());
        assert!(parse_cidr("10.0.0.0/8").is_ok());
        assert!(parse_cidr("not-an-ip").is_err());
    }

    #[test]
    fn expiry_must_be_allowed() {
        let cfg = UploadConfig::default();
        assert!(cfg.resolve_expiry(Some("7d")).unwrap().is_some());
        assert!(cfg.resolve_expiry(Some("2h")).is_err());
        assert!(cfg.resolve_expiry(Some("never")).is_err());
    }

    #[test]
    fn resolves_relative_sqlite_urls() {
        let base = Path::new("/srv/imgo");
        assert_eq!(
            resolve_sqlite_url("sqlite://data/imgo.db?mode=rwc", base),
            "sqlite:///srv/imgo/data/imgo.db?mode=rwc"
        );
        assert_eq!(
            resolve_sqlite_url("sqlite:///abs/imgo.db", base),
            "sqlite:///abs/imgo.db"
        );
        assert_eq!(
            resolve_sqlite_url("sqlite::memory:", base),
            "sqlite::memory:"
        );
    }

    #[test]
    fn default_expiry_must_be_allowed() {
        let mut cfg = Config::default();
        cfg.upload.default_expiry = "2h".into();
        assert!(cfg.validate().is_err());

        cfg.upload.default_expiry = "7d".into();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn unknown_config_keys_are_rejected() {
        let invalid = r#"
            [server]
            max_upload_byte = 100
        "#;
        let result = config::Config::builder()
            .add_source(config::File::from_str(invalid, config::FileFormat::Toml))
            .build()
            .unwrap()
            .try_deserialize::<Config>();
        assert!(result.is_err());
    }

    #[test]
    fn missing_config_uses_builtin_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let cfg = Config::load(&path, false).unwrap();
        cfg.validate().unwrap();

        assert_eq!(cfg.server.bind, "127.0.0.1:8080");
        assert_eq!(cfg.server.api_public_url, "auto");
        assert_eq!(cfg.server.files_public_url, "auto");
        assert_eq!(cfg.storage.dir, dir.path().join("data"));
        assert_eq!(
            cfg.database.url,
            format!(
                "sqlite://{}/imgo.db?mode=rwc",
                dir.path().join("data").display()
            )
        );
    }

    #[test]
    fn explicit_missing_config_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let result = Config::load(&dir.path().join("missing.toml"), true);
        assert!(result.is_err());
    }
}
