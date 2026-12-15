# Operations

## API keys

Keys are managed from the CLI; the secret is printed only once and stored as a
SHA-256 hash:

```bash
imgo keys create --name "scripts"
imgo keys list
imgo keys revoke 1
```

Add `--config /path/to/config.toml` to use a configuration file outside the
current directory (without it, `./config.toml` is loaded when present, otherwise
the built-in defaults plus environment variables are used).

The landing page has tabs to upload and delete images. The upload tab takes an
API key and sends it as a bearer token to the same origin; the key is never
stored by the page. It includes a metadata-stripping toggle that mirrors
`upload.privacy` and shows a preview of the selected image. The delete tab
removes an image given its URL or ID plus the delete token. The page uses the
browser's built-in system fonts only.

`keys list` shows the numeric id, name, key prefix, creation date, last use and
whether the key is active. Hashes and secrets are never displayed.

## Expiration and cleanup

- `expires` must be one of `upload.allowed_expiries`; otherwise the upload is
  rejected.
- If omitted, `upload.default_expiry` is applied.
- `expires=never` only works with `allow_no_expiry = true`.
- A background task (every `retention.cleanup_interval_secs`, at least 30s)
  removes expired rows, unreferenced blobs, abandoned temp files and orphaned
  blobs (for example after a crash between the blob rename and the database
  insert).
- Run cleanup once manually with `imgo gc`; it prints
  counters for the work performed.

## Deduplication

Disk storage is always content-addressed: two rows may share the same blob when
their SHA-256 matches.

`dedup.mode` controls URL reuse:

- `off`: every upload creates a new row and URL, even for identical content.
- `per_uploader` (default): a URL is reused only when the same API key uploads
  identical content again. The response has `deduplicated: true` and **no** new
  delete token (the original was shown on the first upload).
- `global`: a URL is reused for any key. More convenient, but it reveals that
  the file already existed and the new uploader cannot delete it.

If a stored blob is missing or truncated (for example after deleting it
manually from disk), the next identical upload restores it from the uploaded
file and reuses the same row and URL (`deduplicated: true`). Other rows that
share the blob are repaired too.

## Quotas

`[limits]` caps how much each API key may store:

- `max_bytes_per_uploader`: total bytes (0 = unlimited).
- `max_files_per_uploader`: file count (0 = unlimited).

Exceeding a quota returns `507 Insufficient Storage` with a JSON error body.
When the disk itself is full, uploads also return `507`.

Quota checks run under the same lock as upload finalization, so concurrent
uploads cannot exceed the limit.

## Rate limiting

`[rate_limit]` is an in-memory token bucket keyed by API key id:

- `upload_per_minute` and `upload_burst` (0 disables).
- Exceeding it returns `429` with `Retry-After`.

The counters are per process and reset on restart. With several instances
behind a load balancer, each instance limits independently.

## Logs

On startup the server prints a summary: version, configuration source, address,
public URLs, upload limits, storage, dedup mode, rate limit, quotas and the
number of active API keys. It warns when no API keys exist yet, when the
configuration file is missing (defaults are used), and when the public URLs
still use `example.com` placeholders.

Logs are written to stderr, so command output (`keys`, `check`, `gc`) stays on
stdout and can be piped safely.

Each request produces a structured line with a request id (also returned in the
`X-Request-Id` header):

```
INFO request request_id=... method=GET path="/V1StGXR8_Z5j.png" ip=... status=200 latency_ms=1
```

Health probes (`/healthz`) are logged at `debug`. The default level is `info`;
use `RUST_LOG` for more detail:

```bash
RUST_LOG=debug imgo serve
RUST_LOG=warn  imgo serve
```

Client IPs are logged only when `logging.log_client_ip = true`; they are never
stored in the database.

## Tests

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Unit and integration tests cover upload, serving, dedup, deletion, expiration,
API-key authentication and revocation, quotas, rate limiting, conditional GET,
derived public URLs, environment overrides and invalid input.

## Structure

```
src/
  main.rs        startup, CLI and background tasks
  config.rs      TOML loading/validation and environment overrides
  db.rs          SQLite pool and migrations
  storage.rs     content-addressed blobs, temp files and orphan sweep
  image.rs       MIME and dimension detection
  security.rs    API keys, delete tokens and header parsing
  ratelimit.rs   in-memory token bucket
  cleanup.rs     expiration, orphan GC and maintenance
  routes/        upload, serving, deletion and health
migrations/      SQLite schema
static/          landing page
doc/             this documentation
```
