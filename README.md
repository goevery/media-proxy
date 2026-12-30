# GoEvery Media Proxy

Share private media from Google Cloud Storage through Cloud CDN without making
your bucket public or sending files through your app. The proxy targets Cloud Run
behind a global external Application Load Balancer with a serverless network
endpoint group (NEG).

> **In development.** The server validates media paths but doesn’t yet verify
> Signed URLs, read from storage, or serve files.

## Run locally

Install Rust with edition 2024 support, a C compiler, `pkg-config`, and libvips
8.19+ with development headers and JPEG, WebP, and ICC support. No Google Cloud
credentials are needed.

```sh
cargo run --locked
```

The origin accepts only cleartext HTTP/2 (`h2c`). Test it directly with an
HTTP/2-enabled curl in another terminal:

```sh
curl -i --http2-prior-knowledge http://127.0.0.1:8787/photos/cGhvdG8uanBn/raw
```

Expect `HTTP/2 501` and `{"error":"not_implemented"}`. Recipients connect to
the load balancer over HTTPS and don’t need to use `h2c`.

## Configuration

The server reads one environment variable at startup. Restart it to apply changes.

| Variable | Default | Description |
| --- | --- | --- |
| `LISTEN_ADDR` | `127.0.0.1:8787` | IP address and port to listen on. Use brackets for IPv6, e.g. `[::1]:9000`. |

Leave `LISTEN_ADDR` unset to use the default. An empty value, a hostname, or an
invalid address prevents startup. To listen on a different local port:

```sh
LISTEN_ADDR=127.0.0.1:9000 cargo run --locked
```

On Cloud Run, name the container port `h2c` and bind to `0.0.0.0` on that port
(e.g. `LISTEN_ADDR=0.0.0.0:8080`). Use the default TCP startup probe. The server
opens its socket only after initialization and has no health endpoints.

## HTTP API

| Endpoint | Purpose | Current response |
| --- | --- | --- |
| `GET /{alias}/{object}/raw` | File exactly as stored | `501 Not Implemented` |
| `GET /{alias}/{object}/raw/{options}` | Raw file with display or download options | `501 Not Implemented` |
| `GET /{alias}/{object}/image/{options}` | Resized or converted image | `501 Not Implemented` |

A valid path returns `501` with `{"error":"not_implemented"}`. The server checks
path syntax, not whether the bucket or object exists. It ignores the query
string until Signed URL verification is implemented.

| Request | Status | JSON `error` |
| --- | --- | --- |
| Malformed media path or options | `400` | `invalid_path` |
| Unknown `GET` route | `404` | `not_found` |
| Method other than `GET` | `405` | `method_not_allowed` |
| Dimension over the limit or filename extension incompatible with the output format | `422` | `unacceptable_delivery` |

`405` includes `Allow: GET`. `HEAD` responses have no body.

All responses include `Cache-Control: private, no-store` and
`X-Content-Type-Options: nosniff`. Nonempty bodies use `application/json`.

### Media paths

The Bucket Alias must match `[a-z][a-z0-9-]{0,62}`. Encode the entire UTF-8
object name as unpadded Base64URL, including any slashes. Here, `photos` is the
alias and `cGhvdG8uanBn` encodes `photo.jpg`.

```text
/photos/cGhvdG8uanBn/raw
/photos/cGhvdG8uanBn/raw/disposition=attachment
/photos/cGhvdG8uanBn/image/width=320,format=webp
```

List `key=value` options once each, in the order below, separated by commas.
Omit unused options. Write dimensions in decimal without leading zeros.

| Option | Applies to | Values |
| --- | --- | --- |
| `width` | Image | Maximum width in pixels, 1–8192 |
| `height` | Image | Maximum height in pixels, 1–8192 |
| `format` | Image | Required: `jpeg`, `png`, `webp`, or `avif` |
| `disposition` | Both | `inline` or `attachment` |
| `filename` | Both | Complete filename encoded like the object name |

Custom filenames must not contain path separators or control characters. For
images, any extension must match the output format (`.jpg` and `.jpeg` both
match `format=jpeg`).

### Signed URLs (planned)

Your app will issue a Cloud CDN Signed URL. Reserve the query string for
Cloud CDN authentication. Sign the full URL to share one result, or use a URL
prefix to grant access to all matching paths. To share only the WebP preview,
sign the URL for the last example above, not the `/image/` prefix.

Anyone with the link can use it until it expires. Set the expiration to cover
the expected download or playback time. A transfer can stop if the link expires
while Cloud CDN is fetching more data. Retries and seeks then need a new link.
