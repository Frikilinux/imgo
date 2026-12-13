use std::net::IpAddr;
use std::sync::Arc;

use axum::http::{header, HeaderMap};
use ipnet::IpNet;
use sqlx::SqlitePool;

use crate::config::{ClientIpSource, Config};
use crate::ratelimit::RateLimiter;
use crate::storage::Storage;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub db: SqlitePool,
    pub storage: Arc<Storage>,
    pub limiter: Arc<RateLimiter>,
    pub trusted_proxies: Arc<Vec<IpNet>>,
}

impl AppState {
    pub fn new(cfg: Config, db: SqlitePool) -> anyhow::Result<Self> {
        let trusted_proxies = cfg.trusted_proxy_nets()?;
        let limiter = RateLimiter::new(
            cfg.rate_limit.upload_per_minute,
            cfg.rate_limit.upload_burst,
        );
        let storage = Storage::new(&cfg.storage);

        Ok(Self {
            cfg: Arc::new(cfg),
            db,
            storage: Arc::new(storage),
            limiter: Arc::new(limiter),
            trusted_proxies: Arc::new(trusted_proxies),
        })
    }

    /// Public base URL (`scheme://host`) for the current request.
    ///
    /// When the configured URL is `"auto"` it is derived from the `Host`
    /// header, using `CF-Visitor`/`X-Forwarded-Proto` for the scheme when the
    /// peer is a trusted proxy. This lets one deployment serve any domain,
    /// tunnel or port without hardcoding its public name. Returns an empty
    /// string when the host is missing or not in `allowed_hosts`, in which
    /// case callers emit relative URLs.
    pub fn public_base_url(&self, configured: &str, peer: IpAddr, headers: &HeaderMap) -> String {
        if !crate::config::is_auto_url(configured) {
            return configured.to_string();
        }

        let Some(host) = request_host(headers) else {
            return String::new();
        };
        if !self.host_allowed(&host) {
            tracing::debug!(
                host = %host,
                "derived public URL rejected by server.allowed_hosts"
            );
            return String::new();
        }

        format!("{}://{host}", self.request_scheme(peer, headers))
    }

    fn host_allowed(&self, host: &str) -> bool {
        if self.cfg.server.allowed_hosts.is_empty() {
            return true;
        }
        let hostname = host_name(host);
        self.cfg
            .server
            .allowed_hosts
            .iter()
            .any(|allowed| host_name(allowed).eq_ignore_ascii_case(hostname))
    }

    fn request_scheme(&self, peer: IpAddr, headers: &HeaderMap) -> &'static str {
        if !self.trusted_proxies.iter().any(|net| net.contains(&peer)) {
            return "http";
        }

        // Cloudflare sets `CF-Visitor: {"scheme":"https"}`; other proxies set
        // `X-Forwarded-Proto` or a `Forwarded: proto=https` header.
        if let Some(value) = headers.get("cf-visitor").and_then(|v| v.to_str().ok()) {
            if value.contains("\"scheme\":\"https\"") {
                return "https";
            }
        }
        if let Some(value) = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
        {
            if value
                .split(',')
                .next()
                .is_some_and(|proto| proto.trim().eq_ignore_ascii_case("https"))
            {
                return "https";
            }
        }
        if let Some(value) = headers.get("forwarded").and_then(|v| v.to_str().ok()) {
            if value
                .split(';')
                .any(|part| part.trim().eq_ignore_ascii_case("proto=https"))
            {
                return "https";
            }
        }
        "http"
    }

    pub fn client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let is_trusted = |ip: IpAddr| self.trusted_proxies.iter().any(|net| net.contains(&ip));
        if !is_trusted(peer) {
            if headers.contains_key("cf-connecting-ip") {
                warn_forwarded_headers();
            }
            return peer;
        }

        match self.cfg.server.client_ip_source {
            ClientIpSource::Direct => {
                if headers.contains_key("cf-connecting-ip")
                    || headers.contains_key("x-forwarded-for")
                {
                    warn_forwarded_headers();
                }
                peer
            }
            ClientIpSource::Cloudflare => {
                first_header_ip(headers, "cf-connecting-ip").unwrap_or(peer)
            }
            ClientIpSource::XForwardedFor => {
                let Some(header) = headers
                    .get("x-forwarded-for")
                    .and_then(|value| value.to_str().ok())
                else {
                    return peer;
                };
                let parsed: Vec<IpAddr> = header
                    .split(',')
                    .filter_map(|part| part.trim().parse().ok())
                    .collect();
                for ip in parsed.iter().rev() {
                    if !is_trusted(*ip) {
                        return *ip;
                    }
                }
                parsed.first().copied().unwrap_or(peer)
            }
        }
    }
}

fn warn_forwarded_headers() {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            "received a forwarded client IP header but it is being ignored. \
             Behind Cloudflare set client_ip_source = \"cloudflare\" and add the \
             proxy address (e.g. 127.0.0.1/32, ::1/128 for cloudflared) to trusted_proxies"
        );
    });
}

fn first_header_ip(headers: &HeaderMap, name: &str) -> Option<IpAddr> {
    headers
        .get(name)?
        .to_str()
        .ok()?
        .split(',')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// Extracts and validates the `Host` header. Only characters that can appear
/// in a hostname or `host:port` pair are accepted, which prevents an attacker
/// from injecting markup or spaces into URLs derived from the request.
fn request_host(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::HOST)?.to_str().ok()?.trim();
    if value.is_empty() || value.len() > 260 {
        return None;
    }
    let valid = value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':' | b'[' | b']' | b'_')
    });
    valid.then(|| value.trim_end_matches('.').to_ascii_lowercase())
}

/// Hostname part of a `host[:port]` value, for allowlist comparisons.
fn host_name(host: &str) -> &str {
    let host = host.trim_end_matches('.');
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    host.split(':').next().unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::{host_name, request_host};
    use axum::http::{header, HeaderMap, HeaderValue};

    #[test]
    fn parses_and_validates_hosts() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::HOST,
            HeaderValue::from_static("ImGo.Example.COM:8443"),
        );
        assert_eq!(
            request_host(&headers).as_deref(),
            Some("imgo.example.com:8443")
        );

        headers.insert(header::HOST, HeaderValue::from_static("bad host"));
        assert_eq!(request_host(&headers), None);

        headers.insert(header::HOST, HeaderValue::from_static("evil\"><script>"));
        assert_eq!(request_host(&headers), None);
    }

    #[test]
    fn strips_ports_for_allowlist_matching() {
        assert_eq!(host_name("imgo.example.com:8443"), "imgo.example.com");
        assert_eq!(host_name("[::1]:8080"), "::1");
        assert_eq!(host_name("imgo.example.com."), "imgo.example.com");
    }
}
