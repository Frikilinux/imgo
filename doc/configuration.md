# Configuration

The configuration file is optional:

- With no file, the built-in defaults plus `IMGO__...` environment variables
  are used. This is the usual setup in containers.
- With a file, copy `config.toml.example` and adjust it. Passing `--config`
  explicitly makes a missing file an error, so typos are not silent.
- Relative storage paths and SQLite URLs are resolved against the directory
  that contains the configuration file (the process working directory when
  there is no file).

```bash
imgo check                                # defaults + environment
imgo --config config.toml check           # require this file
```

Unknown keys are rejected, so a typo fails at startup instead of being silently
ignored. The obsolete `[auth]` and `[privacy]` sections no longer exist:
uploads always require an API key and client IPs are not stored.

## Precedence

1. Built-in defaults.
2. The TOML file.
3. Environment variables (they win).

## Environment variables

Every option can be set from the environment using the `IMGO` prefix, `__` as
the section/key separator, and the upper-cased key name:

```bash
IMGO__SERVER__BIND=0.0.0.0:9000 \
IMGO__SERVER__MAX_UPLOAD_BYTES=50000000 \
IMGO__STORAGE__FSYNC=false \
IMGO__DEDUP__MODE=global \
  imgo serve
```

Types:

- Strings are used verbatim.
- Integers and booleans are parsed (`true` / `false`).
- Enums use the TOML names: `direct`, `cloudflare`, `x_forwarded_for`, `off`,
  `per_uploader`, `global`.
- Lists are comma-separated. Spaces around items are trimmed and empty items
  are dropped. An empty variable is ignored.

```bash
IMGO__SERVER__TRUSTED_PROXIES="127.0.0.1/32,::1/128,172.18.0.0/16" \
IMGO__SERVER__CORS_ORIGINS="https://app.example,https://admin.example" \
IMGO__SERVER__ALLOWED_HOSTS="imgo.example.com" \
IMGO__UPLOAD__ALLOWED_MIME="image/png,image/jpeg,image/gif" \
IMGO__UPLOAD__ALLOWED_EXPIRIES="1h,7d,30d" \
  imgo --config config.toml check
```

Only variables starting with `IMGO__` are read. An unrelated `IMGO_KEY=...`
used by shell scripts does not affect the server. `RUST_LOG` controls log
verbosity (see [Operations](operations.md#logs)).

### Complete list

| Variable | TOML key | Type | Default |
|---|---|---|---|
| `IMGO__SERVER__BIND` | `server.bind` | string | `127.0.0.1:8080` |
| `IMGO__SERVER__API_PUBLIC_URL` | `server.api_public_url` | string | `"auto"` |
| `IMGO__SERVER__FILES_PUBLIC_URL` | `server.files_public_url` | string | `"auto"` |
| `IMGO__SERVER__ALLOWED_HOSTS` | `server.allowed_hosts` | list | `[]` (any) |
| `IMGO__SERVER__MAX_UPLOAD_BYTES` | `server.max_upload_bytes` | integer | `20000000` |
| `IMGO__SERVER__REQUEST_TIMEOUT_SECS` | `server.request_timeout_secs` | integer | `120` |
| `IMGO__SERVER__CLIENT_IP_SOURCE` | `server.client_ip_source` | enum | `direct` |
| `IMGO__SERVER__TRUSTED_PROXIES` | `server.trusted_proxies` | list | `[]` |
| `IMGO__SERVER__CORS_ORIGINS` | `server.cors_origins` | list | `[]` (disabled) |
| `IMGO__STORAGE__DIR` | `storage.dir` | path | `data` |
| `IMGO__STORAGE__BLOBS_DIR` | `storage.blobs_dir` | path | `data/blobs` |
| `IMGO__STORAGE__TMP_DIR` | `storage.tmp_dir` | path | `data/tmp` |
| `IMGO__STORAGE__FSYNC` | `storage.fsync` | boolean | `true` |
| `IMGO__DATABASE__URL` | `database.url` | string | `sqlite://data/imgo.db?mode=rwc` |
| `IMGO__DATABASE__MAX_CONNECTIONS` | `database.max_connections` | integer | `5` |
| `IMGO__UPLOAD__ALLOWED_MIME` | `upload.allowed_mime` | list | PNG, JPEG, GIF, WebP, AVIF |
| `IMGO__UPLOAD__ALLOW_SVG` | `upload.allow_svg` | boolean | `false` |
| `IMGO__UPLOAD__DEFAULT_EXPIRY` | `upload.default_expiry` | string | `30d` |
| `IMGO__UPLOAD__ALLOWED_EXPIRIES` | `upload.allowed_expiries` | list | `1h,1d,7d,30d,365d` |
| `IMGO__UPLOAD__ALLOW_NO_EXPIRY` | `upload.allow_no_expiry` | boolean | `false` |
| `IMGO__UPLOAD__PRIVACY` | `upload.privacy` | boolean | `true` |
| `IMGO__DEDUP__MODE` | `dedup.mode` | enum | `per_uploader` |
| `IMGO__RATE_LIMIT__UPLOAD_PER_MINUTE` | `rate_limit.upload_per_minute` | integer | `10` |
| `IMGO__RATE_LIMIT__UPLOAD_BURST` | `rate_limit.upload_burst` | integer | `5` |
| `IMGO__RETENTION__CLEANUP_INTERVAL_SECS` | `retention.cleanup_interval_secs` | integer | `600` |
| `IMGO__LIMITS__MAX_BYTES_PER_UPLOADER` | `limits.max_bytes_per_uploader` | integer | `1073741824` (1 GiB) |
| `IMGO__LIMITS__MAX_FILES_PER_UPLOADER` | `limits.max_files_per_uploader` | integer | `1000` |
| `IMGO__LOGGING__LOG_CLIENT_IP` | `logging.log_client_ip` | boolean | `true` |
| `IMGO__UI__ENABLED` | `ui.enabled` | boolean | `true` |

## Settings reference

| Section | Key | Description |
|---|---|---|
| `[server]` | `bind` | Local address the binary listens on. |
| `[server]` | `api_public_url` | Public API URL, or `"auto"` (derive per request). |
| `[server]` | `files_public_url` | Image URL base, or `"auto"` (derive per request). |
| `[server]` | `allowed_hosts` | Hosts accepted for `"auto"` URLs (empty = any). |
| `[server]` | `max_upload_bytes` | Maximum upload size. |
| `[server]` | `request_timeout_secs` | Per-request timeout (HTTP 408). |
| `[server]` | `client_ip_source` | `direct`, `cloudflare` or `x_forwarded_for`. |
| `[server]` | `trusted_proxies` | Peers allowed to send client-IP and scheme headers. |
| `[server]` | `cors_origins` | Allowed API origins (empty disables CORS). |
| `[storage]` | `dir`, `blobs_dir`, `tmp_dir` | Data locations. |
| `[storage]` | `fsync` | `fsync` each upload before committing metadata. |
| `[database]` | `url`, `max_connections` | SQLite URL and pool size. |
| `[upload]` | `allowed_mime` | Allowed image types (detected by content). |
| `[upload]` | `allow_svg` | Accept SVG uploads (disabled by default). |
| `[upload]` | `allowed_expiries` | Accepted `expires` values. |
| `[upload]` | `default_expiry` | Used when `expires` is omitted (must be allowed). |
| `[upload]` | `allow_no_expiry` | Allow `expires=never`. |
| `[upload]` | `privacy` | Strip metadata and use `<id>.<ext>` filenames (default `true`). |
| `[dedup]` | `mode` | `off`, `per_uploader` or `global`. |
| `[rate_limit]` | `upload_per_minute`, `upload_burst` | Per-key limits (0 disables). |
| `[retention]` | `cleanup_interval_secs` | Background cleanup interval. |
| `[limits]` | `max_bytes_per_uploader` | Per-key byte quota (0 disables). |
| `[limits]` | `max_files_per_uploader` | Per-key file quota (0 disables). |
| `[logging]` | `log_client_ip` | Include the client IP in access logs. |
| `[ui]` | `enabled` | Serve the HTML landing page. |

## Public URLs

`server.api_public_url` and `server.files_public_url` accept a fixed URL or the
special value `"auto"` (the default in the example). With `"auto"` the server
builds `scheme://host` from each request:

- `Host` comes from the header that Cloudflare/cloudflared or the reverse proxy
  forwards, so the same binary works with any domain, tunnel or port. Nothing
  needs to change when a tunnel URL rotates.
- The scheme comes from `CF-Visitor` (Cloudflare) or `X-Forwarded-Proto`
  (Caddy/nginx), but only when the TCP peer is listed in `trusted_proxies`;
  otherwise `http` is assumed.
- `server.allowed_hosts` restricts which hosts are accepted (host-header
  injection protection). Empty means any host. If a request's host is not
  allowed, responses contain relative URLs instead.

```toml
[server]
api_public_url = "auto"
files_public_url = "auto"   # the same domain is fine
allowed_hosts = ["imgo.example.com"]
```

Fixed URLs also work. A bare hostname is accepted (`imgo.example.com` becomes
`https://imgo.example.com`; write `http://...` explicitly for local
development):

```toml
[server]
api_public_url = "https://imgo.example.com"
files_public_url = "imgo.example.com"   # same thing
```

With fixed values every generated link uses that base regardless of the
request's `Host`. Nothing is restricted; it only decides which domain appears
in returned URLs and in the landing-page examples. If the domain changes you
must edit the config and restart (use `"auto"` to avoid that).

## Privacy mode

`upload.privacy` is enabled by default:

- EXIF, XMP, IPTC, comments and ICC profiles are removed without re-encoding
  the pixels from PNG, JPEG, WebP and GIF files. JPEG and WebP keep only a
  minimal EXIF Orientation tag when the image relied on it (values 2-8), so
  photos still display upright. AVIF and SVG are currently stored unchanged.
- The original filename is not stored; downloads use `<id>.<ext>`, matching the
  URL.
- The SHA-256 used for deduplication and `ETag` is computed after stripping, so
  two copies of the same image with different metadata deduplicate together.

Override it per upload with `privacy=0` (keep metadata and filename) or
`privacy=1` (strip), as a multipart field or a query parameter:

```bash
curl -H "Authorization: Bearer $IMGO_KEY" \
  -F "file=@photo.jpg" -F "privacy=0" \
  https://imgo.example.com/upload
```

## Validation rules

- `server.bind` must not be empty; `max_upload_bytes`, `request_timeout_secs`
  and `database.max_connections` must be greater than zero.
- `upload.allowed_mime` must contain `image/*` entries.
- `upload.allowed_expiries` must parse as durations (`1h`, `7d`, `30d`,
  `365d`, ...); `never` means no expiration.
- `upload.default_expiry` must appear in `allowed_expiries`, unless it is
  `never` and `upload.allow_no_expiry = true`.
- `server.allowed_hosts` entries must be hostnames, not URLs.
- Public URLs must be `http(s)://...`, a bare hostname, or `"auto"`.
