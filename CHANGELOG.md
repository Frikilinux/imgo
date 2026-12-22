# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0] - 2026-12-21

### Added

- Delete tab on the landing page: remove an image by URL or ID and delete
  token without using the CLI.

### Changed

- Compact 32px buttons and inputs on the landing page, framed input borders,
  a custom expiry dropdown, a tab switcher for Upload/Delete, and a collapsed
  "Show more" API examples section.
- The README links a screenshot of the landing page.

## [0.2.0] - 2026-12-15

### Added

- Privacy mode (`upload.privacy = true` by default): uploads have EXIF, XMP,
  IPTC, comments and ICC metadata stripped losslessly from PNG, JPEG, WebP and
  GIF files (JPEG/WebP keep only a minimal EXIF Orientation tag when needed),
  and the original filename is no longer stored; downloads use `<id>.<ext>`.
  Override per upload with `privacy=0` (keep metadata and filename) or
  `privacy=1`, as a multipart field or query parameter.

### Changed

- Redesigned the landing page with a minimalist monochrome interface. The
  selected image now shows a preview with name, size and type plus Change and
  Remove actions, and the form exposes a metadata-stripping checkbox matching
  `upload.privacy`.

### Fixed

- Selecting a file from the dialog now updates the UI instead of leaving the
  drop zone unchanged; the hidden required file input no longer blocks form
  submission, and deduplicated uploads no longer copy placeholder text as the
  delete token.

## [0.1.1] - 2026-12-13

### Fixed

- The container image now starts without a mounted config file. The default
  command no longer passes an explicit `--config /data/config.toml`, which made
  the server fail with "config file not found" when no configuration was
  mounted. A mounted `/data/config.toml` is still picked up automatically.
- Deduplicated uploads restore a missing or truncated blob instead of returning
  a broken URL, so re-uploading the same image repairs it and every row that
  shares the blob.

### Changed

- GitHub Actions updated to Node.js 24-compatible majors (artifact and Docker
  actions).

## [0.1.0] - 2026-12-13

First release.

### Added

- `POST /upload` for images, with a plain-text `0x0.st`-style response and a
  JSON response via `Accept: application/json` or `?format=json`.
- API-key authentication required for every upload, plus a CLI to create, list
  and revoke keys. Secrets and delete tokens are stored as SHA-256 hashes.
- Image detection by magic bytes (never by extension), configurable MIME
  allowlist, and an optional SVG mode that serves SVG as a sandboxed
  attachment.
- Configurable expiration (`1h` … `365d` or `never`), one-time delete tokens,
  `X-Delete-Token` handling, and a form-based delete endpoint.
- Per-key rate limiting (token bucket) and per-key byte/file quotas; quota or
  full-disk conditions return `507 Insufficient Storage`.
- Content-addressed storage with `off`, `per_uploader` and `global`
  deduplication modes.
- `ETag`, `Last-Modified`, `304 Not Modified`, one-hour cache headers,
  `Accept-Ranges: none`, CORS and cross-origin resource policy for public
  images.
- Public URLs derived from each request (`"auto"`), optional `allowed_hosts`
  allowlist, and support for Cloudflare, Caddy and nginx.
- Background cleanup of expired rows, unreferenced blobs, stale temp files and
  orphaned blobs (for example after a crash between the blob rename and the
  database insert), plus a manual `gc` command.
- `fsync` toggle for uploads, SQLite `synchronous=NORMAL`, `PRAGMA optimize`,
  and per-blob locking during cleanup.
- Structured request logs with a request id (also returned as `X-Request-Id`);
  `/healthz` is logged at `debug`. Logs are written to stderr so CLI output
  stays clean.
- Configuration via TOML and `IMGO__...` environment variables, including
  comma-separated lists. An explicit `--config` with a missing file is an
  error; without it, `./config.toml` is used when present.
- A configuration file is now optional: without one, built-in defaults plus
  environment overrides are used (useful in containers).
- Release workflow on `v*` tags: static musl and glibc binaries for
  `x86_64`/`aarch64`, a source archive, `SHA256SUMS`, build provenance
  attestations, and multi-arch (amd64/arm64) images at
  `ghcr.io/frikilinux/imgo` tagged `latest` and `vX.Y.Z`.
- Alpine-based Docker image running as a non-root user, with a `/healthz`
  healthcheck, built from the release binaries, plus a ready-to-use
  `compose.yaml`.
- Documentation under `doc/` (configuration, API, operations, deployment,
  Docker) and this changelog.

### Changed

- Renamed the project from `aries-paste` to **imgo**: package/binary, CLI,
  `IMGO__` environment prefix, `imgo_` API-key prefix, and the default
  `data/imgo.db`.
- Public URL defaults to `"auto"`; a bare hostname in a fixed URL is normalized
  to `https://`.
- `README.md` is now a short entry point linking to `doc/`.
- CI ignores documentation-only changes on `main` and pull requests.

### Fixed

- Delete tokens are read from `X-Delete-Token` before `Authorization`, so an
  API key and a delete token can be sent together.
- Duration parsing and expiry computation no longer overflow.
- Relative storage paths and SQLite URLs are resolved against the config file
  directory (or the working directory without a file).
- Blob moves fall back to a copy across filesystems (EXDEV); orphaned blobs are
  swept periodically.
- Deduplication and quota checks are serialized against cleanup, so a returned
  URL cannot be deleted concurrently.
- Landing-page configuration values are HTML-escaped, and request hosts used
  for `"auto"` URLs are validated.

### Security

- Uploads always require an API key; anonymous uploads and the old `[auth]` and
  `[privacy]` settings were removed.
- Client IP addresses are only logged, never stored.
- The container runs as a non-root user (UID/GID 10001).
- The project is licensed under GPL-3.0-only (previously MIT).
