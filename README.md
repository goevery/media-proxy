# GoEvery Media Proxy

Share private media from Google Cloud Storage through Cloud CDN without making
your bucket public or sending files through your app. The proxy targets Cloud Run
behind a global external Application Load Balancer with a serverless network
endpoint group (NEG).

> **In development.** The server verifies Cloud CDN Signed URLs, validates media
> paths and resolves Bucket Aliases. The storage client is initialized at startup,
> but HTTP requests don’t yet read from storage or serve files.

## Run locally

Install Rust 1.93+, a C compiler, `pkg-config`, and libvips 8.19+ with development
headers and JPEG, WebP, and ICC support. Use this public test key **only for local
testing**:

```sh
PUBLIC_HOST=media.example.com \
SIGNING_KEYS='test:AAECAwQFBgcICQoLDA0ODw==' \
BUCKET_ALIASES='photos:example-private-photos' \
cargo run --locked
```

The origin accepts only cleartext HTTP/2 (`h2c`). Test it directly with an
HTTP/2-enabled curl in another terminal:

```sh
curl -i --http2-prior-knowledge -H 'Host: media.example.com' \
  'http://127.0.0.1:8787/photos/cGhvdG8uanBn/raw?Expires=4102444800&KeyName=test&Signature=0jUVQcKp5Rk83yjexsB3xZaaubM='
```

Expect `HTTP/2 501` and `{"error":"not_implemented"}`. Remove the query string
and expect `403` instead. The signature covers the public **HTTPS** URL, not
the local address. Recipients connect to the load balancer over HTTPS.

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
The stub runs without local credentials. If `GOOGLE_APPLICATION_CREDENTIALS`
is set, it must point to a readable, valid ADC file. Startup doesn’t fetch a
token or check bucket permissions. For media reads, the Cloud Run service
account will need `storage.objects.get` on the configured objects.

On Cloud Run, name the container port `h2c` and bind to `0.0.0.0` on that port
(e.g. `LISTEN_ADDR=0.0.0.0:8080`). Use the default TCP startup probe. The server
opens its socket only after initialization and has no health endpoints.

## HTTP API

| Endpoint | Purpose | Current authorized response |
| --- | --- | --- |
| `GET /{alias}/{object}/raw` | File exactly as stored | `501 Not Implemented` |
| `GET /{alias}/{object}/raw/{options}` | Raw file with display or download options | `501 Not Implemented` |
| `GET /{alias}/{object}/image/{options}` | Resized or converted image | `501 Not Implemented` |

The server verifies the Signed URL before parsing any `GET` path. Without a
valid signature, even malformed or unknown paths return `403`. An authorized
request with a valid path and a configured Bucket Alias normally returns `501`
with `{"error":"not_implemented"}`. The server doesn’t check whether the bucket
or object exists.

Each instance admits up to 64 concurrent Raw requests across all Bucket Aliases.
If all slots are occupied, additional Raw requests receive `503` with
`Retry-After: 2` instead of waiting. Image Transformations don’t use these slots.

| Request | Status | JSON `error` |
| --- | --- | --- |
| Malformed media path or options | `400` | `invalid_path` |
| Missing, expired, invalid or out-of-scope Signed URL | `403` | `forbidden` |
| Unknown `GET` route or Bucket Alias | `404` | `not_found` |
| Method other than `GET` | `405` | `method_not_allowed` |
| Dimension over the limit or filename extension incompatible with the output format | `422` | `unacceptable_delivery` |
| Raw capacity exhausted | `503` | `overloaded` |

`405` includes `Allow: GET`. `HEAD` responses have no body.

All responses include `Cache-Control: private, no-store`, `Vary: Origin` and
`X-Content-Type-Options: nosniff`. Nonempty bodies use `application/json`.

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
| `format` | Image | Required: `jpeg`, `png`, `webp`, or `avif` |
| `disposition` | Both | `inline` or `attachment` |
| `filename` | Both | Complete filename encoded like the object name |

Custom filenames must not contain path separators or control characters. For
images, any extension must match the output format (`.jpg` and `.jpeg` both
match `format:jpeg`).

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
