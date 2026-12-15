# imgo

A minimal, API-key-only image hosting API in the style of `0x0.st`, written in
Rust with `axum`, SQLite and local disk storage.

![imgo web interface](https://ik.imagekit.io/zotta/Assets/imgo_webui.png)

## Documentation

- [Configuration](doc/configuration.md) — every option and every environment
  variable, public URLs, validation rules.
- [API](doc/api.md) — upload, fetch, delete, health, response formats and errors.
- [Operations](doc/operations.md) — API keys, expiration and cleanup,
  deduplication, quotas, logs and tests.
- [Deployment](doc/deployment.md) — Caddy, nginx and Cloudflare.
- [Docker](doc/docker.md) — published images, Compose, volumes and local builds.

## Quick start

Requirements: Rust stable and no system SQLite (the database is created and
migrated on startup).

```bash
# From the repository root
RUSTUP_TOOLCHAIN=stable CARGO_TARGET_DIR=target cargo build --release
```

The binary is written to `$CARGO_TARGET_DIR/release/imgo` (for the command
above, `target/release/imgo`). Choose the directory with an environment
variable or a local, git-ignored `.cargo/config.toml`:

```toml
[build]
target-dir = "target"
```

Configure and run:

```bash
# Optional: copy the example to customise the built-in defaults
cp config.toml.example config.toml

./target/release/imgo check              # validate the resolved configuration
./target/release/imgo keys create --name web
./target/release/imgo serve
```

The CLI:

```
imgo [--config config.toml] <command>

  serve                 Run the HTTP server (default)
  check                 Validate and print the parsed configuration
  gc                    Run expiration/cleanup once, then exit
  keys create --name N  Create an API key (printed only once)
  keys list             List API keys
  keys revoke <id>      Revoke an API key
```

The landing page at `/` has an API-key field and uploads to the same origin, so
it also works through tunnels and reverse proxies.

## License

GNU General Public License v3.0 (GPL-3.0-only). See [LICENSE](LICENSE).

Copyright (C) 2026 The imgo Authors.
