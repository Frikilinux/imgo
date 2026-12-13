# Deployment

imgo can be exposed directly, behind Caddy/nginx, behind a Cloudflare tunnel, or
in Docker. Uploads and images may share one hostname or use two.

## Reverse proxies (Caddy, nginx)

imgo only needs the standard forwarded headers. **Do not enable PROXY
protocol** (`proxy_protocol v2` in Caddy, `proxy_protocol` on the nginx
`listen` directive): it is a binary preamble that HTTP servers do not parse, so
every request would fail. Use `X-Forwarded-For` / `X-Forwarded-Proto` instead.

In both cases, add the proxy's address or Docker subnet to
`server.trusted_proxies`; otherwise the client IP is ignored and `"auto"` URLs
fall back to `http`.

### Caddy

```caddyfile
imgo.example.com {
    reverse_proxy imgo:8080
}
```

Caddy sets `X-Forwarded-For` and `X-Forwarded-Proto` on its own. With
`client_ip_source = "cloudflare"` the app reads `CF-Connecting-IP`, which Caddy
forwards untouched. `"auto"` URLs detect `https` from `CF-Visitor` even when
Caddy talks to imgo over plain HTTP.

### nginx

```nginx
server {
    listen 80;
    server_name imgo.example.com;

    # Must be >= server.max_upload_bytes; nginx defaults to 1m and would
    # return its own 413 before the request reaches imgo.
    client_max_body_size 21m;

    location / {
        proxy_pass http://imgo:8080;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        # Stream uploads instead of buffering them to disk first.
        proxy_request_buffering off;
        proxy_read_timeout 120s;   # >= server.request_timeout_secs
    }
}
```

`$http_host` preserves the public port (if any) so `"auto"` URLs keep it.
Behind Cloudflare, keep `client_ip_source = "cloudflare"`: nginx forwards
`CF-Connecting-IP` unchanged, and `CF-Visitor` still determines the scheme.
Without Cloudflare, use `client_ip_source = "x_forwarded_for"`.

## Cloudflare

Uploads and images can share a single hostname (`imgo.example.com`) or use two
(`api.example.com` for `/upload`, `i.example.com` for `GET /{id}`). With
`api_public_url = "auto"` and `files_public_url = "auto"` no hostname is
hardcoded, so a `trycloudflare.com` quick tunnel, a named tunnel, or a domain
change requires no config edit.

Considerations:

1. **Real client IP and scheme:** with `client_ip_source = "cloudflare"` the
   app reads `CF-Connecting-IP`, and `"auto"` URLs use `CF-Visitor` to detect
   `https`. Both are honored only when the immediate peer is in
   `trusted_proxies`:
   - `cloudflared` on the host: `["127.0.0.1/32", "::1/128"]`.
   - `cloudflared` in a Docker network: the network's subnet, e.g.
     `["172.16.0.0/12"]` (or `["172.18.0.0/16"]` for the compose default).

   The client IP is used for logging only (rate limiting is keyed by API key).
2. **Protected origin:** the origin should not be reachable directly from the
   Internet, or forwarded headers can be spoofed. Use a tunnel, or restrict the
   firewall to Cloudflare ranges.
3. **Cache:** images are served with `max-age=3600`; Cloudflare may keep a copy
   for up to an hour after a file expires or is deleted. Immediate edge purges
   would require the Cloudflare API.
4. **API caching:** `/upload` responses and errors use `Cache-Control:
   no-store`, and the landing page uses `no-cache`. Avoid "Cache Everything"
   rules on the API host.
5. **Bot protection:** if Cloudflare challenges `curl` clients, add an exception
   for `/upload` or for that subdomain.
6. **Limits:** the free plan accepts bodies up to 100 MB; the default here is
   20 MiB and is configurable.

## Docker

No image is published yet. If you build one, keep these points in mind:

- `[server] bind` must be `0.0.0.0:8080` (not `127.0.0.1`), and mount a volume
  for `[storage] dir` and the SQLite file.
- Relative paths in the TOML are resolved against the config file's directory,
  so mount the config next to the data or use absolute paths.
- With `cloudflared` in another container, add the compose network's subnet to
  `trusted_proxies` so `CF-Connecting-IP`, `CF-Visitor` and `"auto"` URLs work.
- `api_public_url` / `files_public_url` can stay `"auto"`; the tunnel hostname
  is taken from each request.
- Variables are useful for per-environment values. All options are supported,
  including lists:

  ```yaml
  environment:
    IMGO__SERVER__BIND: "0.0.0.0:8080"
    IMGO__SERVER__TRUSTED_PROXIES: "172.18.0.0/16"
    IMGO__SERVER__MAX_UPLOAD_BYTES: "50000000"
    IMGO__SERVER__ALLOWED_HOSTS: "imgo.example.com"
    IMGO__UPLOAD__ALLOWED_MIME: "image/png,image/jpeg,image/webp"
    IMGO__UI__ENABLED: "false"
  ```

See [Configuration](configuration.md) for the full environment variable list.
