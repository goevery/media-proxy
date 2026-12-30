# GoEvery Media Proxy

Share private media from Google Cloud Storage through Cloud CDN without making
your bucket public or sending files through your app. The proxy targets Cloud Run
behind a global external Application Load Balancer with a serverless network
endpoint group (NEG).

> **In development.** The server recognizes media paths but doesn’t yet verify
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

Media routes return `{"error":"not_implemented"}`. Unknown `GET` paths return
`404` with `{"error":"not_found"}`. Other methods return `405` with `Allow: GET`
and `{"error":"method_not_allowed"}`. `HEAD` responses have no body.

All responses include `Cache-Control: private, no-store` and
`X-Content-Type-Options: nosniff`. Nonempty bodies use `application/json`.

### Media URLs (planned)

Your app will issue a Cloud CDN Signed URL. Anyone with the link can use it until
it expires. Sign an exact URL to share one result, or a URL prefix to grant
access to all matching paths.

Set the expiration to cover the expected download or playback time. A transfer
can stall or stop if the link expires while Cloud CDN is fetching more data.
After expiration, retries and seeks require a new Signed URL.

Here, `photos` is a Bucket Alias and `cGhvdG8uanBn` encodes the object name
`photo.jpg`. The examples omit the signature query string.

```text
/photos/cGhvdG8uanBn/raw
/photos/cGhvdG8uanBn/raw/disposition=attachment
/photos/cGhvdG8uanBn/image/width=320,format=webp
```

To share only the WebP preview, sign the last URL, not the `/image/` prefix.

Encode the entire object name as unpadded Base64URL of its UTF-8 bytes. List
`key=value` options in the order below, separated by commas. Omit unused options
and reserve the query string for Cloud CDN authentication.

| Option | Applies to | Values |
| --- | --- | --- |
| `width` | Image | Maximum width in pixels |
| `height` | Image | Maximum height in pixels |
| `format` | Image | Required: `jpeg`, `png`, `webp`, or `avif` |
| `disposition` | Both | `inline` or `attachment` |
| `filename` | Both | Complete filename encoded like the object name |

The current server matches only the path structure. A `501` response does not
mean the options or signature are valid.
