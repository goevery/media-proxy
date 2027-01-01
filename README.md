# GoEvery Media Proxy

GoEvery Media Proxy is a lightweight server for streaming private media and
transforming images on the fly.

The proxy is opinionated about [deployment](#deployment). It runs on Cloud Run,
reads files from private Google Cloud Storage buckets and uses Cloud CDN's native
Signed URLs to control access. This is the only architecture we support. Other
setups may not work.

## How it works

Suppose you want to share a preview of `photo.jpg` for five minutes. Your app
checks the user's permissions and creates a [Cloud CDN Signed URL](https://docs.cloud.google.com/cdn/docs/using-signed-urls)
for the preview. Anyone with the link can view it until it expires.

**Before signing**, the URL describes the preview:

```text
https://media.example.com/photos/cGhvdG8uanBn/image/width:320,format:webp
```

- `media.example.com` is your **media domain**, the public hostname your app
  uses for Signed URLs.
- `photos` is a **Bucket Alias**, a short name you choose for a private Cloud
  Storage bucket.
- `cGhvdG8uanBn` is `photo.jpg` encoded as unpadded Base64URL. This keeps the
  object name in one path segment even if it contains slashes.
- `image/width:320,format:webp` requests a WebP preview up to 320 pixels wide.

**After signing**, the URL includes the expiration time (`Expires`), the signing
key’s name (`KeyName`) and the signature (`Signature`):

```text
https://media.example.com/photos/cGhvdG8uanBn/image/width:320,format:webp?Expires=1700000300&KeyName=media-v1&Signature=DDm3HgKmJ9iwgazzF2vVR7Xw4s0=
```

Cloud CDN verifies the signature. On a cache miss, the proxy checks it again
and generates the preview.

The **full URL** above grants access only to a WebP up to 320 pixels wide.
[Signing the photo’s image URL prefix](#signing-a-url-prefix) lets the recipient
request other sizes and formats, including full resolution.

## Deployment

Run the [published image](https://github.com/goevery/media-proxy/releases) on
Cloud Run behind a **global external Application Load Balancer** with Cloud CDN.
A [serverless network endpoint group (NEG)](https://docs.cloud.google.com/load-balancing/docs/https/setup-global-ext-https-serverless)
connects the load balancer to Cloud Run.

```mermaid
flowchart LR
    Client[Client] --> CDN[Cloud CDN]
    CDN -->|Cache miss| Run[Media Proxy<br/>Cloud Run]
    Run --> GCS[(Cloud Storage)]
```

### Dedicated media domain

GoEvery Media Proxy expects a dedicated subdomain for media delivery, such as
`media.example.com`. Your app uses this domain for all media links, even when
the files come from different buckets.

### Bucket aliases

To keep storage bucket names out of public URLs, GoEvery Media Proxy requires
an alias for each bucket it serves. Aliases must match `[a-z][a-z0-9-]{0,62}`.

In this example, `photos` points to `my-private-photos` and `docs` points to
`my-private-docs`. The `/raw` suffix requests each file as stored.

| URL before signing | Cloud Storage object |
| --- | --- |
| `https://media.example.com/photos/cGhvdG8uanBn/raw` | `gs://my-private-photos/photo.jpg` |
| `https://media.example.com/docs/cmVwb3J0LnBkZg/raw` | `gs://my-private-docs/report.pdf` |

### Signing keys

Your app signs URLs with a secret key. Cloud CDN and the proxy [verify each
signature](https://docs.cloud.google.com/cdn/docs/using-signed-urls#security_considerations)
using the same key. Anyone with the key can sign links for **all configured buckets**.

Create the secret in Secret Manager with Terraform:

```hcl
resource "google_secret_manager_secret" "signing_keys" {
  secret_id = "media-signing-keys"

  replication {
    auto {
    }
  }
}
```

Add the key values outside Terraform before using the remaining examples.
Store one to three comma-separated `name:key` pairs, such as
`media-v1:<base64url-key>`.
Each key is 16 random bytes encoded as padded Base64URL.

```hcl
# Read the existing version used by your app. Restrict access to Terraform
# state because it contains the key values in plaintext.
data "google_secret_manager_secret_version_access" "signing_keys" {
  secret  = google_secret_manager_secret.signing_keys.secret_id
  version = "1"
}
```

### Cloud Run

The container requires [HTTP/2 (`h2c`)](https://docs.cloud.google.com/run/docs/configuring/http2)
on port `8080` and all three environment variables below. Keep the default TCP
startup probe.

```hcl
# Cloud Run request logs can include private media paths. Exclude these
# entries from log sinks even if load balancer logging is off.
resource "google_cloud_run_v2_service" "media" {
  name     = "media-proxy"
  location = "us-central1"

  # Allow internal traffic, but require internet requests to go through
  # the load balancer so Cloud CDN can check Signed URLs.
  ingress = "INGRESS_TRAFFIC_INTERNAL_LOAD_BALANCER"

  # Turn off the default run.app URL so even internal callers can't
  # use it to bypass the load balancer.
  default_uri_disabled = true

  # Let requests reach the proxy without a Google identity token
  # so the proxy can authorize them using Signed URLs.
  invoker_iam_disabled = true

  template {
    # Grant this service account storage.objects.get on the objects it serves
    # and roles/secretmanager.secretAccessor on the media-signing-keys secret.
    service_account = "media-proxy@my-project.iam.gserviceaccount.com"

    # ...
    containers {
      image = "us-docker.pkg.dev/every-oss/media-proxy/media-proxy:v0.1.0"

      ports {
        name           = "h2c"
        container_port = 8080
      }

      # Use one lowercase hostname without a scheme, port or path.
      # Serve it over HTTPS without rewriting the signed host or path.
      env {
        name  = "PUBLIC_HOST"
        value = "media.example.com"
      }

      # Map aliases to bucket names using comma-separated alias:bucket pairs.
      env {
        name  = "BUCKET_ALIASES"
        value = "photos:my-private-photos,docs:my-private-docs"
      }

      # Cloud Run reads the keys from Secret Manager at startup.
      env {
        name = "SIGNING_KEYS"
        value_source {
          secret_key_ref {
            secret  = google_secret_manager_secret.signing_keys.secret_id
            version = data.google_secret_manager_secret_version_access.signing_keys.version
          }
        }
      }
      # ...
    }
  }
}
```

### Recommended Cloud CDN settings

```hcl
resource "google_compute_region_network_endpoint_group" "media" {
  name                  = "media-proxy"
  network_endpoint_type = "SERVERLESS"
  region                = "us-central1" # Same region as the Cloud Run service.

  cloud_run {
    service = google_cloud_run_v2_service.media.name
  }
}

resource "google_compute_backend_service" "media" {
  name                  = "media-proxy"
  load_balancing_scheme = "EXTERNAL_MANAGED"
  enable_cdn            = true

  backend {
    group = google_compute_region_network_endpoint_group.media.id
  }

  cdn_policy {
    # Respect the proxy's cache headers for unsigned requests.
    cache_mode = "USE_ORIGIN_HEADERS"

    # Cloud CDN can reuse signed responses for an hour without extending
    # link lifetimes. Browsers still receive Cache-Control: private, no-store.
    signed_url_cache_max_age_sec = 3600

    # Avoid caching a 404 while a file is still uploading.
    negative_caching = false
  }

  # Keep Signed URLs out of load balancer request logs.
  log_config {
    enable = false
  }
  # ...
}

# Cloud CDN needs each key's value, not a Secret Manager reference.
locals {
  key_pairs = split(",", data.google_secret_manager_secret_version_access.signing_keys.secret_data)
  signing_keys = {
    for pair in local.key_pairs : split(":", pair)[0] => split(":", pair)[1]
  }
}

resource "google_compute_backend_service_signed_url_key" "media" {
  # Only key names are public. Keep the values sensitive.
  for_each = nonsensitive(toset(keys(local.signing_keys)))

  backend_service = google_compute_backend_service.media.name
  name            = each.key
  key_value       = local.signing_keys[each.key]
}

resource "google_compute_url_map" "media" {
  name            = "media-proxy"
  default_service = google_compute_backend_service.media.id

  # Only enable CORS if JavaScript on another origin needs to read the media.
  # Preserve the proxy's Vary: Origin header so cached responses stay separate.
  default_route_action {
    cors_policy {
      disabled          = false
      allow_origins     = ["https://app.example.com"]
      allow_methods     = ["GET"]
      allow_credentials = false
    }
  }
  # ...
}
```

## Signing URLs

Sign the public HTTPS URL on your server. These TypeScript examples for Node.js
use the `media-v1` key and set a five-minute expiration.

For `encodedKey`, pass only the padded Base64URL value after `media-v1:` in
Secret Manager. Omit the key name, colon and any other `name:key` pairs.

Node.js omits padding with `base64url`, which is correct for object names and
filenames. The `paddedBase64Url` helper keeps the padding Cloud CDN expects on
signatures and URL prefixes.

```typescript
import { createHmac } from "node:crypto";

function paddedBase64Url(bytes: Buffer): string {
  return bytes.toString("base64").replaceAll("+", "-").replaceAll("/", "_");
}

function signature(message: string, encodedKey: string): string {
  const key = Buffer.from(encodedKey, "base64url");
  return paddedBase64Url(createHmac("sha1", key).update(message).digest());
}

function previewUrl(encodedKey: string): string {
  const object = Buffer.from("photo.jpg").toString("base64url");
  const url = `https://media.example.com/photos/${object}/image/width:320,format:webp`;
  const expires = Math.floor(Date.now() / 1000) + 300;
  const message = `${url}?Expires=${expires}&KeyName=media-v1`;
  return `${message}&Signature=${signature(message, encodedKey)}`;
}
```

### Signing a URL prefix

To let the recipient change the size or format, sign the prefix through
`/image/` instead of the full URL. Reuse the helpers above:

```typescript
function imagePrefixUrl(encodedKey: string): string {
  const prefix = "https://media.example.com/photos/cGhvdG8uanBn/image/";
  const encodedPrefix = paddedBase64Url(Buffer.from(prefix));
  const expires = Math.floor(Date.now() / 1000) + 300;
  const query = `URLPrefix=${encodedPrefix}&Expires=${expires}&KeyName=media-v1`;
  return `${prefix}width:320,format:webp?${query}&Signature=${signature(query, encodedKey)}`;
}
```

## Serving media

Your app can show a WebP preview of `photo.jpg` and offer the full JPEG for
download without storing two copies. Use `/image` to generate the preview on
demand and `/raw` to serve the file unchanged.

| Action | `GET` path for `photo.jpg` before signing |
| --- | --- |
| Display unchanged | `/photos/cGhvdG8uanBn/raw` |
| Download as `cover.jpg` | `/photos/cGhvdG8uanBn/raw/disposition:attachment,filename:Y292ZXIuanBn` |
| Preview as WebP | `/photos/cGhvdG8uanBn/image/width:320,format:webp` |

Each path starts with `/{alias}/{object}`. Encode the entire UTF-8 object name,
including any slashes, as unpadded Base64URL. Custom filenames use the same
encoding, so `cover.jpg` becomes `Y292ZXIuanBn`.

Options go after `/raw/` or `/image/`, leaving the query string for
[signing](#signing-urls). Separate `key:value` pairs with commas and keep them
in the order below, skipping any you don't need.

| Option | Applies to | Values |
| --- | --- | --- |
| `width`, `height` | `/image` | Maximum pixels per side, `1` to `8192` without leading zeros |
| `format` | `/image` | Required: `jpeg`, `png`, `webp` or `avif` |
| `disposition` | Both | `inline` to display, `attachment` to download |
| `filename` | Both | No path separators or control characters. For `/image`, omit the extension or match the output format. |

### Browser display and downloads

By default, the browser can display the preview inline. If the user saves it,
the proxy suggests `photo.webp` through the `Content-Disposition` header:

```http
Content-Disposition: inline; filename="photo.webp"
```

For `/raw`, the proxy checks the file contents rather than the extension. It
allows inline display for JPEG, PNG, WebP, AVIF, GIF, MP4, WebM, MOV, MP3, M4A,
AAC, Ogg, WAV, FLAC and PDF. Other files download as attachments. Requesting
`disposition:inline` for those files returns `422`.

### Resizing and converting images

The proxy corrects orientation, then fits the image within the requested bounds
without cropping, stretching or padding. For a 1200 × 900 photo,
`width:320,height:180,format:webp` produces a **240 × 180 WebP** because the
photo reaches the height limit first. The response headers `X-Result-Width`
and `X-Result-Height` report the actual dimensions.

| | Formats | Limits |
| --- | --- | --- |
| Input | JPEG, PNG, WebP, AVIF, HEIC, GIF, TIFF, JPEG XL, static SVG | 32 MiB, 50 MP, 16,384 px per side |
| Output | JPEG, PNG, WebP, AVIF | 10 MiB, 8,192 px per side |

The proxy never enlarges raster images. SVG can scale up and requires at least
one dimension. The proxy strips metadata from every output. PNG, WebP and AVIF
preserve transparency, while JPEG uses a white background.

For animations and multipage files, `/image` converts only the first frame or
page. Use `/raw` to keep the whole sequence.

### Seeking and resuming downloads

Only `/raw` supports byte ranges and conditional requests. To resume a download
after 1,024 bytes, send `Range: bytes=1024-` with the previous response's `ETag`
in `If-Range`. If the file changed, the proxy sends the full file so you can
restart.

| Request | Response |
| --- | --- |
| One valid range | `206` with `Content-Range`, or `416` if no bytes match |
| Missing, malformed or multiple ranges | `200` with the full file |
| `If-Range` | Full file unless the strong `ETag` or exact `Last-Modified` date matches |
| `If-None-Match` or `If-Modified-Since` | `304` if unchanged, before ranges. `If-None-Match` takes precedence. |

Cloud CDN may fetch a video in several ranges. If the Signed URL expires before
it requests the next range, playback can stop.

### Troubleshooting

The proxy returns JSON errors such as `{"error":"not_found"}`. Cloud CDN and
the load balancer may return different bodies.

- **403:** Changing the path or options invalidates a full URL signature. Sign
  the updated URL before retrying.
- **422:** Check the file format and image limits. In Cloud Storage, leave the
  object's `Content-Encoding` unset or use `identity` (no extra encoding).
- **503:** The proxy is at capacity. Wait for the delay in `Retry-After` before
  retrying.
