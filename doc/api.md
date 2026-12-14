# API

All endpoints are served by the same binary. Uploads require an API key; image
downloads are public.

## Authentication

Every upload needs a key, either as a bearer token or a custom header:

```
Authorization: Bearer imgo_...
X-API-Key: imgo_...
```

Keys are created from the CLI (see [Operations](operations.md#api-keys)). The
secret is printed only once and stored as a SHA-256 hash. Revoked keys are
rejected with `401`.

## Upload an image

```
POST /upload
Content-Type: multipart/form-data
```

Fields:

| Field | Required | Description |
|---|---|---|
| `file` | yes | The image. Only `upload.allowed_mime` types are accepted, detected by content (magic bytes), never by filename. |
| `expires` | no | One of `upload.allowed_expiries` (`1h`, `7d`, `30d`, ...) or `never` when enabled. Defaults to `upload.default_expiry`. |
| `format` | no | `json` forces the JSON response. |
| `privacy` | no | `1`/`true` strips metadata and the original filename; `0`/`false` keeps them. Defaults to `upload.privacy` (always enabled by default). Can also be passed as a query parameter. |

The response is plain text (`URL\n`) by default, compatible with `0x0.st`.
Send `Accept: application/json` or `?format=json` for JSON.

```bash
curl -H "Authorization: Bearer $IMGO_KEY" \
  -F "file=@photo.png" -F "expires=7d" \
  https://imgo.example.com/upload
# https://imgo.example.com/V1StGXR8_Z5j.png
```

Response headers:

| Header | Meaning |
|---|---|
| `X-Delete-Token` | Token to delete the image. Shown only on the first upload. |
| `X-Expires-At` | Expiration time in RFC 3339. |
| `X-Deduplicated` | `true` when an existing URL was reused. |

### JSON response

```bash
curl -H "Authorization: Bearer $IMGO_KEY" \
  -H "Accept: application/json" \
  -F "file=@photo.png" \
  https://imgo.example.com/upload
```

```json
{
  "url": "https://imgo.example.com/V1StGXR8_Z5j.png",
  "id": "V1StGXR8_Z5j",
  "mime": "image/png",
  "size": 123456,
  "width": 1920,
  "height": 1080,
  "expires_at": "2027-01-11T12:00:00+00:00",
  "delete_token": "…",
  "deduplicated": false
}
```

`?format=json` forces JSON as well; an `Accept` header that lists
`application/json` is also honored.

## Fetch an image

```
GET /{id}
GET /{id}.{ext}
```

```bash
curl -OJ https://imgo.example.com/V1StGXR8_Z5j.png
```

The response includes:

- `Content-Type` from the stored MIME type, `X-Content-Type-Options: nosniff`.
- `ETag` (SHA-256), `Last-Modified`, `Cache-Control: public, max-age=3600,
  stale-while-revalidate=60`.
- `Accept-Ranges: none`.
- `Access-Control-Allow-Origin: *` and
  `Cross-Origin-Resource-Policy: cross-origin`, so images can be embedded
  anywhere.
- `Content-Disposition` with `<id>.<ext>` in privacy mode, or the sanitized
  original filename when the upload used `privacy=0` (`inline`, or `attachment`
  for SVG).

A matching `If-None-Match` (or `If-Modified-Since`) returns `304 Not Modified`
without a body.

Expired files return `410 Gone` until cleanup removes them.

## Delete an image

```bash
curl -X DELETE \
  -H "X-Delete-Token: <delete-token>" \
  https://imgo.example.com/V1StGXR8_Z5j.png
```

`X-Delete-Token` takes precedence over `Authorization`, so a client may send
its API key in `Authorization` and the delete token separately. For
compatibility, `Authorization: Bearer <delete-token>` also works when no
`X-Delete-Token` header is present.

A form endpoint is available as well:

```bash
curl -X POST -d "token=<delete-token>" \
  https://imgo.example.com/V1StGXR8_Z5j.png/delete
```

Deleting removes the row and, if no other row references the same blob, the
blob itself.

## Health

```bash
curl https://imgo.example.com/healthz
```

Returns `200 OK`. Health probes are logged at `debug`.

## Errors

Errors are always JSON, with `Cache-Control: no-store`:

```json
{"error": {"code": "unsupported_media_type", "message": "content type 'text/plain' is not allowed"}}
```

| Status | `code` | When |
|---|---|---|
| `400` | `bad_request` | Invalid multipart body, missing/empty file, invalid `expires`, oversized form field. |
| `401` | `unauthorized` | Missing, invalid or revoked API key. |
| `403` | `forbidden` | Wrong delete token. |
| `404` | `not_found` | Unknown file id. |
| `408` | `request_timeout` | Request exceeded `server.request_timeout_secs`. |
| `410` | `gone` | File expired (not yet cleaned up). |
| `413` | `payload_too_large` | Body or file exceeds `server.max_upload_bytes`. |
| `415` | `unsupported_media_type` | Content is not an allowed image type. |
| `429` | `too_many_requests` | Per-key rate limit; includes `Retry-After`. |
| `500` | `internal_error` | Unexpected server failure. |
| `507` | `quota_exceeded` | Per-key quota reached. |
| `507` | `storage_full` | The disk is full (`ENOSPC`). |

## Expiration

- `expires` must be one of `upload.allowed_expiries`; otherwise the upload is
  rejected with `400`.
- If omitted, `upload.default_expiry` is applied.
- `expires=never` only works with `allow_no_expiry = true`.
- Cleanup runs in the background and can be triggered with
  `imgo gc`.
