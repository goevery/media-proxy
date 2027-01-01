# GoEvery Media Proxy

Share private media from Google Cloud Storage through Cloud CDN without making
your bucket public or sending files through your app. The proxy targets Cloud Run
behind a global external Application Load Balancer with a serverless network
endpoint group (NEG).

> **In development.** Signed requests can stream full or partial Raw files from
> Google Cloud Storage or transform an image into a static JPEG, PNG, WebP or AVIF.

## Run locally

On Linux, install Rust 1.93+, a C compiler, `pkg-config`, and the development
packages for libvips 8.19+, libwebp 1.0+, libheif 1.22+, libjxl 0.7+,
libxml2 2.13+ and zlib 1.2.9+. libvips needs ICC, JPEG, PNG, WebP, HEIF,
GIF, TIFF, JPEG XL and SVG (librsvg) support. Install libheif plugins for AV1
encoding and for decoding AV1 and HEVC images and sequences (e.g. dav1d and
libde265 1.1.3+). Startup checks the required codecs
before listening. `cargo test --locked` also needs the dav1d 1.3+ development
package.

Use this public test key **only for local testing**. Never use it with a bucket
containing private files.

```sh
PUBLIC_HOST=media.example.com \
SIGNING_KEYS='test:AAECAwQFBgcICQoLDA0ODw==' \
BUCKET_ALIASES='photos:example-private-photos' \
cargo run --locked
```

The origin accepts only cleartext HTTP/2 (`h2c`). Test it directly with an
HTTP/2-enabled curl in another terminal. This signed request deliberately exceeds
an image dimension limit so it tests authorization without contacting storage:

```sh
curl -i --http2-prior-knowledge -H 'Host: media.example.com' \
  'http://127.0.0.1:8787/photos/cGhvdG8uanBn/image/width:8193,format:webp?Expires=4102444800&KeyName=test&Signature=S6YxFNbXtzdUJvx5q2g3UzGe3HE='
```

Expect `HTTP/2 422` and `{"error":"unacceptable_delivery"}`. Remove the query string
and expect `403` instead. The signature covers the public **HTTPS** URL, not
the local address. Recipients connect to the load balancer over HTTPS.

## Build for Cloud Run

Use Buildah on an AVX2-capable Linux amd64 host. The `verify` target checks
formatting and Clippy, then runs the Cargo tests, including the codec matrix,
in the non-root Distroless runtime. The default target builds only the service.

```sh
buildah build --layers --target verify .
buildah build --layers -t media-proxy .
```

CI also checks that the production image rejects unsigned requests over h2c
and exits cleanly on `SIGTERM`. These checks need no Google Cloud credentials.

## Release images

CI publishes the tested `linux/amd64` image under the GitHub release tag.
The first release is planned as `v0.1.0`. Once published, pull it with:

```sh
podman pull us-docker.pkg.dev/every-oss/media-proxy/media-proxy:v0.1.0
```

Release tags are immutable. There is no `latest` tag. Publishing an image
does not deploy it to Cloud Run.

## Run the container

The image listens on `0.0.0.0:8080`. On Cloud Run, set the container port to
`8080`, name it `h2c`, and use the default TCP startup probe. Supply `PUBLIC_HOST`,
`SIGNING_KEYS` and `BUCKET_ALIASES` at runtime. The server opens its socket only
after initialization and has no health endpoints. On `SIGTERM`, it stops
accepting connections and gives in-flight HTTP/2 streams up to 9 seconds to
finish. Longer transfers may be interrupted.

To try the curl example above against the image, export the three local test
variables from the `cargo run` example and run:

```sh
podman run --rm --read-only -p 127.0.0.1:8787:8080 \
  -e PUBLIC_HOST -e SIGNING_KEYS -e BUCKET_ALIASES localhost/media-proxy
```

## Configuration

The server validates these environment variables before listening. Restart it to
apply changes. For `SIGNING_KEYS` and `BUCKET_ALIASES`, separate `key:value`
pairs with commas. Don’t repeat keys or add whitespace or a trailing comma.

| Variable | Default | Description |
| --- | --- | --- |
| `PUBLIC_HOST` | Required | Lowercase public DNS hostname, e.g. `media.example.com`. No scheme, port, path or trailing dot. |
| `SIGNING_KEYS` | Required | One to three `name:key` pairs. Use the same keys as Cloud CDN. |
| `BUCKET_ALIASES` | Required | One or more `alias:bucket` pairs, e.g. `photos:private-photos,docs:private-docs`. |
| `LISTEN_ADDR` | `127.0.0.1:8787` | IP address and port to listen on. Use brackets for IPv6, e.g. `[::1]:9000`. |

Use unique, case-sensitive key names matching `[A-Za-z0-9_-]{1,63}`. Each key
is 16 random bytes encoded as padded Base64URL. Supply `SIGNING_KEYS` as a
secret. Every configured key can authorize every Bucket Alias.

Map each alias once to a bare GCS bucket name, without `gs://` or a path.
Only configured aliases work in URLs. Never repurpose an alias for unrelated
content: existing Signed URLs still refer to it.

The storage client uses Google Cloud Application Default Credentials (ADC).
For local storage reads, run `gcloud auth application-default login` or set
`GOOGLE_APPLICATION_CREDENTIALS` to a valid ADC file. On Cloud Run, use the
attached service account. The runtime identity needs `storage.objects.get` on
the configured objects. Startup doesn’t fetch a token or check bucket permissions.

## Logging

The proxy writes single-line JSON to stdout for startup (including `listen_addr`),
fatal errors, connection failures and each finished origin request. Cloud CDN
cache hits don’t reach the proxy.

Check `outcome` as well as `httpRequest.status`: a `200` can still end in an
interrupted transfer. The proxy omits the status if it never sent headers.
`httpRequest.latency` covers the whole stream, `headers_ms` measures time to
headers and `write_wait_ms` totals waits for HTTP/2 flow control. `response_bytes`
counts body bytes accepted by HTTP/2, not confirmed receipt by the recipient.
A valid W3C `traceparent` links the summary to its trace.

- **Raw:** `storage_reads` counts object read attempts. `body_wait_ms` measures
  time waiting for response data after headers, separate from HTTP/2 backpressure.
- **Image Transformations:** `queue_ms`, `download_ms` and `processing_ms` cover
  admission waits, input download and waiting for the worker. The summary includes
  input bytes, input and output formats and actual result dimensions when known.

A cancelled or timed-out request records only the time it waited, even if native
processing continues. Stages that never started are omitted.

Application logs omit URLs, filenames and storage identifiers. Logging is best
effort: if the queue fills or a write fails, the next successful runtime entry
reports `dropped_logs`. Cloud Run’s separate request logs can include private
media paths. Review log retention and exports before serving private files.

## HTTP API

| Endpoint | Purpose | Current authorized response |
| --- | --- | --- |
| `GET /{alias}/{object}/raw` | File exactly as stored | `200`, `206` or `304` |
| `GET /{alias}/{object}/raw/{options}` | Raw file with display or download options | `200`, `206` or `304` |
| `GET /{alias}/{object}/image/{options}` | Static image re-encoded in the requested format, optionally resized | `200` |

The server verifies the Signed URL before parsing any `GET` path. Without a
valid signature, even malformed or unknown paths return `403`.

Raw `200` and `206` responses include `Accept-Ranges: bytes`, `Content-Length`,
`Last-Modified` and a strong `ETag`. Objects with non-identity `Content-Encoding`
are rejected. A compressed archive stored without that encoding remains eligible.

- A matching `If-None-Match` returns `304` without a body, even with a range.
  Without `If-None-Match`, `If-Modified-Since` returns `304` if unchanged.
- A single `Range` such as `bytes=10-99`, `bytes=10-` or `bytes=-100` returns
  `206` with `Content-Range` if satisfiable, otherwise `416` with
  `Content-Range: bytes */{size}`. Malformed or multiple ranges are ignored.
- With `If-Range`, the strong ETag or modification date must match exactly.
  Otherwise the server ignores the range and returns the complete file.

Raw media type detection uses the first 4 KiB, not filenames or storage metadata.
Recognized JPEG, PNG, WebP, AVIF, GIF, MP4, WebM, MOV, MP3, M4A, AAC, Ogg, WAV,
FLAC and PDF files default to inline display. Other files are attachments;
unrecognized content uses `application/octet-stream`. Force a download with
`disposition:attachment`. Explicit `disposition:inline` requires an eligible type.
Type detection does not validate or sanitize files.

### Image Transformations

Transform JPEG, PNG, WebP, AVIF, HEIC, GIF, TIFF, JPEG XL or static SVG into
any of the four formats below. For animations and multipage images, `/image`
uses only the first frame or page. The result is always a re-encoded static
image, even when the format and dimensions stay the same. Use `/raw` to keep
all frames or pages. BMP and ICO are Raw-only and return `422` on `/image`.

| `format` | `Content-Type` | Default extension | Encoding |
| --- | --- | --- | --- |
| `jpeg` | `image/jpeg` | `.jpg` | Quality 80; transparency composited over white |
| `png` | `image/png` | `.png` | Lossless, compression level 6 |
| `webp` | `image/webp` | `.webp` | Lossy, quality 79 |
| `avif` | `image/avif` | `.avif` | Lossy, quality 63 |

The proxy corrects orientation before fitting the image within the requested
bounds. It preserves proportions, never crops or enlarges raster images,
converts colors to sRGB, strips metadata and preserves alpha except for JPEG.
Grayscale images can stay single-channel with the sRGB tone curve.
Responses default to inline display and include `Content-Length`, `X-Result-Width`
and `X-Result-Height` (actual pixels). Ranges and conditional headers are ignored.
A failed transformation never returns the Raw file.

For SVG, supply `width` or `height` in the URL. The proxy rasterizes SVG
in process at the fitted size, which can exceed its intrinsic size. Use static
UTF-8 artwork with pixel dimensions or a `viewBox`. Shapes, paths, groups,
gradients, masks, patterns and local fragment references are supported. Text,
embedded images, stylesheets, scripts, animation and external resources are
rejected.

The entire input must fit in 32 MiB. The input canvas or page is limited to
50 million pixels and 16,384 pixels per side, before resizing.
Results are limited to 10 MiB and 8,192 pixels per side. If a result would
exceed a limit, the proxy returns `422` instead of silently resizing it further.

Each instance has independent limits for Raw requests and Image Transformations,
shared across all Bucket Aliases:

- **Raw:** 64 active requests, no waiting queue.
- **Image Transformations:** 2 active requests and up to 64 waiting for at most
  10 seconds each. After admission, downloading, processing and writing the
  response share one 30-second deadline. Expiry returns `504` before headers
  or resets the unfinished stream afterward. The slot stays occupied until
  processing ends and the encoded buffer is released, even on disconnect.

When capacity is exhausted or the queue wait expires, the server returns `503`
with `Retry-After: 2`.

If the HTTP/2 peer blocks a Raw write for 30 seconds, the origin resets that
stream and frees its slot. Each partial write restarts the timer. Waiting for GCS
has a separate 30-second read inactivity limit. Neither limits total Raw download time.

| Request | Status | JSON `error` |
| --- | --- | --- |
| Malformed media path or options | `400` | `invalid_path` |
| Missing, expired, invalid or out-of-scope Signed URL | `403` | `forbidden` |
| Unknown `GET` route, Bucket Alias or missing object | `404` | `not_found` |
| Method other than `GET` | `405` | `method_not_allowed` |
| Unsatisfiable single byte range | `416` | `range_not_satisfiable` |
| Unsupported encoding, ineligible inline media, invalid or unsupported transformation, exceeded image limit or incompatible extension | `422` | `unacceptable_delivery` |
| Unexpected internal failure | `500` | `internal_error` |
| Storage or credential failure | `502` | `storage_failure` |
| Capacity exhausted or queue wait expired | `503` | `overloaded` |
| Storage timeout or Image Transformation deadline exceeded | `504` | `timeout` |

`405` includes `Allow: GET`. `HEAD` responses have no body.

All responses include `Cache-Control: private, no-store`, `Vary: Origin` and
`X-Content-Type-Options: nosniff`. Errors before streaming use `application/json`.
If a read fails after headers are sent, the stream terminates without an error body.

### Media paths

The Bucket Alias must match `[a-z][a-z0-9-]{0,62}`. Encode the entire UTF-8
object name as unpadded Base64URL, including any slashes. Here, `photos` is the
alias and `cGhvdG8uanBn` encodes `photo.jpg`.

```text
/photos/cGhvdG8uanBn/raw
/photos/cGhvdG8uanBn/raw/disposition:attachment
/photos/cGhvdG8uanBn/image/width:320,format:webp
```

List `key:value` options once each, in the order below, separated by commas.
Use literal `:` and `,` with no whitespace or trailing comma. Omit unused
options. Write dimensions in decimal without leading zeros.

| Option | Applies to | Values |
| --- | --- | --- |
| `width` | Image | Maximum width in pixels, 1–8192 |
| `height` | Image | Maximum height in pixels, 1–8192 |
| `format` | Image | Required: `jpeg`, `png`, `webp` or `avif` |
| `disposition` | Both | `inline` or `attachment` |
| `filename` | Both | Complete filename encoded like the object name |

Custom filenames must not contain path separators or control characters. For
transformed images, any extension must match the output format (both `.jpg` and
`.jpeg` are accepted for JPEG). If there is no extension, the proxy adds the
format’s default extension.

### Signed URLs

Your app issues a Cloud CDN Signed URL. Reserve the query string for the
fields below, in this order and case. `Expires` is a future Unix timestamp in
seconds. Sign the exact bytes shown, without a newline, using HMAC-SHA1 with
the decoded key. Append `&Signature=` and the padded Base64URL result.

- **One Delivery:** sign `https://{host}{path}?Expires={seconds}&KeyName={name}`.
- **URL prefix:** sign `URLPrefix={prefix}&Expires={seconds}&KeyName={name}`
  and use it as the query on a matching URL. Encode the public HTTPS origin
  and optional path prefix as padded Base64URL. Matching is textual: end a
  subtree prefix with `/`. An `/image/` prefix grants every transformation
  of that file, not just one preview.

This Python 3 example uses the local test key and prints one URL of each kind:

```python
import base64, hmac, time

key = base64.urlsafe_b64decode("AAECAwQFBgcICQoLDA0ODw==")
fields = f"Expires={int(time.time()) + 300}&KeyName=test"
prefix = "https://media.example.com/photos/cGhvdG8uanBn/image/"
url = prefix + "width:320,format:webp"

def encode(data):
    return base64.urlsafe_b64encode(data).decode("ascii")

def sign(text):
    return text + "&Signature=" + encode(hmac.digest(key, text.encode(), "sha1"))

print(sign(url + "?" + fields))
print(url + "?" + sign("URLPrefix=" + encode(prefix.encode()) + "&" + fields))
```

Cloud CDN can forward the original Signed URL in `x-client-request-url` after
removing the query. The proxy verifies that URL against the actual hostname
and path. Duplicate headers or conflicting credentials return `403`.

Anyone with the link can use it until it expires. Set the expiration to cover
the expected download or playback time. A transfer can stop if the link expires
while Cloud CDN is fetching more data. Retries and seeks then need a new link.
