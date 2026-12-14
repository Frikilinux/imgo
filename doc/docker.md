# Docker

Container images are published to the GitHub Container Registry:

```
ghcr.io/frikilinux/imgo
```

| Tag | Meaning |
|---|---|
| `latest` | Latest stable release (not published for pre-releases). |
| `v0.1.1` | Exact release, matching the Git tag. |

Platforms: `linux/amd64` and `linux/arm64`. The image is Alpine-based and
contains the static musl binary built by the release workflow; nothing is
compiled inside the image.

## Quick start

```bash
docker compose up -d
```

A configuration file is **not required**: the image starts with the built-in
defaults, and `compose.yaml` sets the values that matter in a container. To
customize everything, copy the example and mount it (optional):

```bash
cp config.toml.example config.toml
# uncomment the config volume in compose.yaml
```

The repository ships a ready-to-use [`compose.yaml`](../compose.yaml):

```yaml
services:
  imgo:
    image: ghcr.io/frikilinux/imgo:latest
    container_name: imgo
    restart: unless-stopped
    ports:
      - "8080:8080"
    environment:
      # Bind inside the container (overrides the built-in default).
      IMGO__SERVER__BIND: "0.0.0.0:8080"

      # Public URLs. "auto" derives scheme://host from each request; set a
      # fixed URL if the API and images use different domains.
      # IMGO__SERVER__API_PUBLIC_URL: "auto"
      # IMGO__SERVER__FILES_PUBLIC_URL: "auto"

      # Proxy networks allowed to send CF-Connecting-IP / CF-Visitor /
      # X-Forwarded-* (Caddy, nginx or cloudflared).
      # IMGO__SERVER__TRUSTED_PROXIES: "172.18.0.0/16"

      # Expiration for uploads that omit "expires".
      # Must be one of upload.allowed_expiries.
      # IMGO__UPLOAD__DEFAULT_EXPIRY: "30d"

      # Strip EXIF/XMP/IPTC/ICC metadata and serve files as "<id>.<ext>"
      # instead of the original filename (default true).
      # IMGO__UPLOAD__PRIVACY: "true"
    volumes:
      # Optional: mount a config file. It overrides the built-in defaults;
      # the environment variables above still override the file.
      # - ./config.toml:/data/config.toml:ro
      - imgo-data:/data/data
    healthcheck:
      test: ["CMD", "wget", "-qO-", "http://127.0.0.1:8080/healthz"]
      interval: 30s
      timeout: 3s
      retries: 3
      start_period: 10s

volumes:
  imgo-data:
```

Or without Compose (note the bind override; the built-in default is
`127.0.0.1:8080`):

```bash
docker run -d --name imgo \
  -p 8080:8080 \
  -e IMGO__SERVER__BIND=0.0.0.0:8080 \
  -v imgo-data:/data/data \
  --restart unless-stopped \
  ghcr.io/frikilinux/imgo:latest
```

Create the first API key inside the container:

```bash
docker exec imgo imgo keys create --name web
```

## Configuration

- A config file is optional. Without one, the built-in defaults plus
  `IMGO__...` environment variables are used; with one, mount it at
  `/data/config.toml`.
- `server.bind` defaults to `127.0.0.1:8080`, so containers must set
  `IMGO__SERVER__BIND=0.0.0.0:8080` (Compose already does).
- `storage.dir`, `blobs_dir`, `tmp_dir` and `database.url` are relative to the
  config file (or to `/data` when there is none), so everything lands in
  `/data/data`.
- `api_public_url` and `files_public_url` default to `"auto"`; with a reverse
  proxy or tunnel this is the usual choice.
- Precedence: built-in defaults < mounted `config.toml` < environment variables.
  The `IMGO__...` values above still apply when a config file is mounted.
- Behind Caddy, nginx or cloudflared, set `IMGO__SERVER__TRUSTED_PROXIES` (and
  the matching `IMGO__SERVER__CLIENT_IP_SOURCE`) so client IPs are read and
  `"auto"` URLs use `https`.
- Any option can be overridden with `IMGO__...` variables, for example:

  ```yaml
  environment:
    IMGO__SERVER__TRUSTED_PROXIES: "172.18.0.0/16"
    IMGO__SERVER__MAX_UPLOAD_BYTES: "50000000"
    IMGO__UI__ENABLED: "false"
  ```

  See [Configuration](configuration.md) for the complete list.

## Volumes and permissions

The image runs as UID/GID `10001` and creates `/data/data` with that ownership.
Docker copies that ownership into a new **named volume** (`imgo-data`), so the
Compose setup needs no manual `chown`.

If you use a **bind mount** instead, set the owner yourself:

```bash
mkdir -p ./data
sudo chown -R 10001:10001 ./data
```

and mount it as `./data:/data/data`.

## Healthcheck

The image includes a `HEALTHCHECK` that calls `/healthz` through busybox
`wget`. Docker will report the container as `healthy` once the server is
listening.

## Updating

```bash
docker compose pull
docker compose up -d
```

Or pin a version in `compose.yaml`:

```yaml
image: ghcr.io/frikilinux/imgo:v0.1.1
```

## Building the image locally

The Dockerfile only packages a prebuilt binary, so download it from a release
(or compile it yourself) and place it in `dist/`:

```bash
# amd64 (use aarch64-unknown-linux-musl for arm64)
curl -LO https://github.com/Frikilinux/imgo/releases/download/v0.1.1/imgo-0.1.1-x86_64-unknown-linux-musl.tar.gz
tar -xzf imgo-0.1.1-x86_64-unknown-linux-musl.tar.gz
mkdir -p dist
install -m755 imgo-0.1.1-x86_64-unknown-linux-musl/imgo dist/imgo-amd64

docker build --build-arg TARGETARCH=amd64 -t imgo:local .
```

For a multi-arch local build, place **both** binaries in `dist/`
(`dist/imgo-amd64` and `dist/imgo-arm64`) and let buildx set `TARGETARCH` per
platform (requires buildx and QEMU):

```bash
docker buildx build --platform linux/amd64,linux/arm64 \
  -t imgo:local --output type=oci,dest=imgo-multiarch.tar .
```

## Notes

- Use `v0.1.1` or later. The `v0.1.0` image started with an explicit
  `--config /data/config.toml`; when no config was mounted, add
  `command: ["serve"]` to work around it.
- The GHCR package is private after the first push unless you make it public in
  the package settings.
- For Caddy/nginx and Cloudflare configuration see
  [Deployment](deployment.md).
