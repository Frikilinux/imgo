# imgo documentation

A minimal, API-key-only image hosting API in the style of `0x0.st`, written in
Rust with `axum`, SQLite and local disk storage.

Build, run and configuration quick start: see the project
[README](../README.md).

- [Configuration](configuration.md) — every option and every environment
  variable, public URLs, validation rules.
- [API](api.md) — upload, fetch, delete, health, response formats and errors.
- [Operations](operations.md) — API keys, expiration and cleanup,
  deduplication, quotas, logs and tests.
- [Deployment](deployment.md) — Caddy, nginx and Cloudflare.
- [Docker](docker.md) — published images, Compose, volumes and local builds.
