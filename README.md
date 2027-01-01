# GoEvery Media Proxy

**GoEvery Media Proxy** is a lightweight server for streaming private media and
transforming images on the fly. It runs on Cloud Run and serves files from
Google Cloud Storage through Cloud CDN.

You can replace download endpoints and thumbnail generation jobs with a few
lines of URL-signing code. If you redesign your site and need new image sizes,
change the URLs you sign instead of reprocessing your entire image library.

[Deploy the container](#deploy-the-container) · [Configure Cloud CDN](#configure-cloud-cdn) · [Sign a URL](#sign-a-url) · [Delivery reference](#delivery-reference)

## Features

| Feature | What you can do |
| --- | --- |
| **Private delivery** | Issue expiring links for a single file, a specific preview or a URL prefix. Keep your buckets private. |
| **Image transformations** | Resize and convert nine input formats to JPEG, PNG, WebP or AVIF. Correct orientation, strip metadata and preserve transparency where the format supports it. |
| **Media streaming** | Let users seek through video and audio or resume large downloads with HTTP byte ranges. |
| **Downloads** | Serve files unchanged, choose between inline display and download, and set a filename without renaming the object in storage. |

## How it works

Your app checks access and signs a URL. Use it in an `<img>`, `<video>` or
`<audio>` tag, or share it as a download link.

Cloud CDN checks the signature before serving a cached file. On a cache miss,
the proxy verifies the link, reads the file from your bucket and applies any
requested image transformations. Two users with different Signed URLs for the
same preview can share one cached copy.

## Deploy the container

Use the published image `us-docker.pkg.dev/every-oss/media-proxy/media-proxy:v0.1.0`
on Cloud Run. Pin a [release](https://github.com/goevery/media-proxy/releases) tag
or image digest. There is no `latest` tag.

Add the Terraform excerpts to the same module. They use `hashicorp/google`
8.12.0 and cover Cloud Run, the CDN backend and a URL map. You supply the
private bucket, IAM grants and HTTPS frontend. Configure the provider for
`var.project_id` and enable the Cloud Run, Compute Engine, Secret Manager, IAM
and Cloud Storage APIs.

### Prepare access and signing keys

1. Choose a dedicated hostname such as `media.example.com`. Set `var.bucket_name`
   to the private bucket's name without `gs://`.
2. Create a `media-proxy` service account. Grant it `storage.objects.get` on the
   objects it serves. The predefined `roles/storage.objectViewer` role on the
   bucket also grants listing, which the proxy doesn't need.
3. Create a Secret Manager secret named `media-signing-keys`. Grant the service
   account `roles/secretmanager.secretAccessor` on that secret. Give your
   server-side signing app access to the same key.
4. Generate 16 random bytes once and encode them as padded Base64URL. Supply
   the encoded value as `var.cdn_key` through your secret store. Cloud CDN takes
   the key and its name as separate fields. The proxy expects `name:key`.

Protect Terraform state, plans and backups. The Google provider stores the CDN
key in state even with `sensitive = true`. Anyone with that key can sign links
for **all** configured buckets.

```hcl
variable "project_id" { type = string }
variable "bucket_name" { type = string }
variable "cdn_key" {
  type      = string
  sensitive = true
}

resource "google_secret_manager_secret_version" "media" {
  secret      = "projects/${var.project_id}/secrets/media-signing-keys"
  secret_data = "media-v1:${var.cdn_key}"
}
```

### Configure Cloud Run

Set the container port to `8080` and name it `h2c`. The image listens on
`0.0.0.0:8080` and requires [HTTP/2 to the container](https://docs.cloud.google.com/run/docs/configuring/http2).
Keep Cloud Run's default TCP startup probe. The proxy has no HTTP health endpoint.

Restrict internet traffic to the load balancer and disable the default `run.app`
URL. Disable the Invoker IAM check so the load balancer can reach Cloud Run.
Cloud CDN can forward unsigned requests, so the proxy checks the signature
before reading any file.

```hcl
resource "google_cloud_run_v2_service" "media" {
  name                 = "media-proxy"
  location             = "us-central1"
  ingress              = "INGRESS_TRAFFIC_INTERNAL_LOAD_BALANCER"
  default_uri_disabled = true
  invoker_iam_disabled = true

  template {
    service_account                  = "media-proxy@${var.project_id}.iam.gserviceaccount.com"
    execution_environment            = "EXECUTION_ENVIRONMENT_GEN2"
    max_instance_request_concurrency = 8

    containers {
      image = "us-docker.pkg.dev/every-oss/media-proxy/media-proxy:v0.1.0"
      resources {
        limits   = { cpu = "2", memory = "2Gi" }
        cpu_idle = true
      }
      ports {
        name           = "h2c"
        container_port = 8080
      }
      env {
        name  = "PUBLIC_HOST"
        value = "media.example.com"
      }
      env {
        name  = "BUCKET_ALIASES"
        value = "photos:${var.bucket_name}"
      }
      env {
        name = "SIGNING_KEYS"
        value_source {
          secret_key_ref {
            secret  = "media-signing-keys"
            version = google_secret_manager_secret_version.media.version
          }
        }
      }
    }
  }
}
```

Adjust the region and hostname for your deployment. Start with the example's
2 CPUs, 2 GiB of memory and concurrency of 8, then measure with your files.

| Required setting | Value |
| --- | --- |
| `PUBLIC_HOST` | Lowercase public hostname without scheme, port, path or trailing dot. |
| `BUCKET_ALIASES` | One or more `alias:bucket` pairs, e.g. `photos:private-photos,docs:private-docs`. Use bare bucket names without `gs://`. |
| `SIGNING_KEYS` | One to three `name:key` pairs. Use the same names and keys on Cloud CDN. Key names match `[A-Za-z0-9_-]{1,63}` and are case-sensitive. |

Separate pairs with commas. Omit whitespace, duplicate names and trailing commas.
Deploy a new revision to change the settings or secret version. For key rotation,
add the new key to both the proxy and CDN before issuing links with it. Keep the
old key on both until its links expire.

## Configure Cloud CDN

Use a **global external Application Load Balancer**. Connect Cloud Run through a
serverless network endpoint group (NEG) in the service's region. Serverless NEGs
ignore the backend `protocol` setting and don't support backend health checks.

```hcl
resource "google_compute_region_network_endpoint_group" "media" {
  name                  = "media-proxy"
  region                = google_cloud_run_v2_service.media.location
  network_endpoint_type = "SERVERLESS"
  cloud_run { service = google_cloud_run_v2_service.media.name }
}

resource "google_compute_backend_service" "media" {
  name                  = "media-proxy"
  load_balancing_scheme = "EXTERNAL_MANAGED"
  enable_cdn            = true

  backend { group = google_compute_region_network_endpoint_group.media.id }
  cdn_policy {
    cache_mode                   = "USE_ORIGIN_HEADERS"
    signed_url_cache_max_age_sec = 3600
    negative_caching             = false
    request_coalescing           = true
  }
  log_config { enable = false }
}

resource "google_compute_backend_service_signed_url_key" "media" {
  backend_service = google_compute_backend_service.media.name
  name            = "media-v1"
  key_value       = var.cdn_key
}

resource "google_compute_url_map" "media" {
  name            = "media-proxy"
  default_service = google_compute_backend_service.media.id
}
```

### Connect your media domain

1. [Configure the HTTPS frontend](https://docs.cloud.google.com/load-balancing/docs/https/setup-global-ext-https-serverless).
   Attach the URL map and a certificate for `PUBLIC_HOST` to a target HTTPS proxy.
   Route port 443 on a reserved global IP to that proxy. Avoid host and path rewrites.
2. Run `terraform init`, review `terraform plan` and deploy with `terraform apply`.
   Confirm the backend has its signing key before pointing DNS at the global IP.
3. Once the certificate is active, [check your deployment](#check-your-deployment)
   with a private test file.

### Recommended cache and privacy settings

- **Cache freshness:** Start with one hour for signed responses. After a
  five-minute link expires, another valid link can reuse the cached file.
  Recipients get `Cache-Control: private, no-store`. Use a new object name for
  each revision if recipients need the new bytes at once.
- **Cache misses:** Leave negative caching off so a `404` before upload doesn't
  hide a new file. Request coalescing can reduce duplicate work on concurrent
  misses. A small video seek can still trigger a much larger CDN range fetch.
- **Browser access:** Leave CORS off unless another site needs to read responses
  from JavaScript. Set a URL map `cors_policy` with explicit origins, `GET` and
  no credentials. Expose the headers your app reads, such as `ETag`,
  `Content-Range`, `X-Result-Width` and `X-Result-Height`. Preserve `Vary: Origin`.
- **Privacy:** Keep load balancer request logging off. Cloud Run's automatic
  request logs can contain private media paths. Exclude them from log sinks
  before serving private files. Keep the proxy's application logs for diagnostics.

## Sign a URL

Authorize the recipient in your app before you sign. Use a full URL to grant one
Delivery, including its size, format and filename. For example, if `photos` is
the Bucket Alias for a bucket containing `users/123.jpg`, you can sign any of
these paths:

| Delivery | Path to sign |
| --- | --- |
| The photo as stored | `/photos/dXNlcnMvMTIzLmpwZw/raw` |
| A download named `photo.jpg` | `/photos/dXNlcnMvMTIzLmpwZw/raw/disposition:attachment,filename:cGhvdG8uanBn` |
| A WebP preview up to 320 pixels wide | `/photos/dXNlcnMvMTIzLmpwZw/image/width:320,format:webp` |

This Python 3 example uses the same `PUBLIC_HOST` and `SIGNING_KEYS` values as
Cloud Run. Run it on your server. Keep keys and Signed URLs out of logs.

```python
import base64
import hmac
import os
import time

host = os.environ["PUBLIC_HOST"]
keys = dict(pair.split(":", 1) for pair in os.environ["SIGNING_KEYS"].split(","))
key_name = "media-v1"
key = base64.urlsafe_b64decode(keys[key_name])


def encode(data):
    return base64.urlsafe_b64encode(data).decode("ascii")


def sign(path, expires):
    url = f"https://{host}{path}?Expires={expires}&KeyName={key_name}"
    signature = encode(hmac.digest(key, url.encode(), "sha1"))
    return f"{url}&Signature={signature}"


obj = encode("users/123.jpg".encode()).rstrip("=")
path = f"/photos/{obj}/image/width:320,format:webp"
preview_url = sign(path, int(time.time()) + 300)
```

Send `preview_url` to the recipient as is. Anyone with the link can reuse it
until `Expires` (Unix seconds). Allow time for playback and retries: a download
can stop if Cloud CDN needs more bytes after the link expires.

For a [prefix grant](https://docs.cloud.google.com/cdn/docs/using-signed-urls),
sign `URLPrefix={prefix}&Expires={seconds}&KeyName={name}` instead of the full
URL. Encode the public HTTPS prefix with **padded** Base64URL. Append those fields
and `&Signature={signature}` to a matching URL after `?`. Matching is textual.
A prefix ending in `/photos/dXNlcnMvMTIzLmpwZw/image/` grants **all** transformations
of that photo, including full resolution. Sign the exact URL for a thumbnail.

### Check your deployment

Put a test JPEG at `users/123.jpg` in the bucket behind `photos`. Send these
`GET` requests over HTTPS. `curl -I` sends `HEAD`, which the proxy rejects.

| Request | Expected response |
| --- | --- |
| `preview_url` from the example | `200 image/webp` with `X-Result-Width` at most `320` and `X-Result-Height` in pixels |
| Same path without the query, even after a successful request | `403` |
| `sign(f"/photos/{obj}/raw", int(time.time()) + 300)` with `Range: bytes=0-9` | `206` with the first ten bytes and `Content-Range: bytes 0-9/{size}` |

## Delivery reference

Use `GET /{alias}/{object}/raw`, `GET /{alias}/{object}/raw/{options}` or
`GET /{alias}/{object}/image/{options}`. Reserve the query string for signing.

A Bucket Alias matches `[a-z][a-z0-9-]{0,62}`. Encode the complete UTF-8 object
name, including slashes, as **unpadded** Base64URL. Use the same encoding for a
custom filename. Base64URL doesn't hide the name from recipients.

Write options once each in this order, separated by literal commas. Use
`key:value` without spaces. Omit unused options.

| Option | Applies to | Values |
| --- | --- | --- |
| `width`, `height` | Image | Maximum pixels per side, `1` to `8192`, without leading zeros |
| `format` | Image | Required: `jpeg`, `png`, `webp` or `avif` |
| `disposition` | Both | `inline` or `attachment` |
| `filename` | Both | Complete filename without path separators or control characters. Match the output extension for images (`.jpg` or `.jpeg` for JPEG), or omit it to use the default. |

### Raw files

Use `disposition:attachment` to force a download. Recognized JPEG, PNG, WebP,
AVIF, GIF, MP4, WebM, MOV, MP3, M4A, AAC, Ogg, WAV, FLAC and PDF files default
to inline display. Other types download as attachments and return `422` if you
request `inline`. Omit `Content-Encoding` on stored objects or use `identity`.

- A full `GET` returns `200`. A single range such as `bytes=10-99`, `bytes=10-`
  or `bytes=-100` returns `206` with `Content-Range`. Malformed or multiple ranges
  return the full file. An unsatisfiable range returns `416` with
  `Content-Range: bytes */{size}`.
- Use the strong `ETag` with `If-None-Match`, or `Last-Modified` with
  `If-Modified-Since`. A match returns `304` before range handling.
  `If-None-Match` takes precedence if you send both.
- To resume a download, send `Range` and `If-Range` with the strong ETag or
  exact modification date. A mismatch returns the full file.

### Image Transformations

Convert JPEG, PNG, WebP, AVIF, HEIC, GIF, TIFF, JPEG XL or static SVG to JPEG,
PNG, WebP or AVIF. For animations and multipage files, you get a static image
of the first frame or page. Use Raw to preserve the whole file or to serve BMP
and ICO files.

The proxy corrects orientation, fits the image within your bounds without
cropping or stretching, and strips metadata. Raster images keep their original
size if smaller than the bounds. PNG, WebP and AVIF preserve transparency. JPEG
uses a white background.

For SVG, specify `width` or `height` in the URL. You can scale up static UTF-8
artwork with pixel dimensions or a `viewBox`. Omit text, scripts, stylesheets,
embedded images and external resources.

| Limit | Input | Output |
| --- | --- | --- |
| File size | 32 MiB | 10 MiB |
| Dimensions | 16,384 pixels per side and 50 million pixels total | 8,192 pixels per side |

Read `X-Result-Width` and `X-Result-Height` for the output dimensions. Image
requests ignore ranges and conditional headers. A failed transformation returns
an error instead of the Raw file.

### Errors

The proxy returns JSON such as `{"error":"not_found"}` before streaming starts.
Cloud CDN and the load balancer can return different error bodies. If a transfer
stops after headers, check `outcome` in the proxy logs before retrying.

| Status | Proxy error | Check |
| --- | --- | --- |
| `400` | `invalid_path` | Name encoding, option order and syntax |
| `403` | `forbidden` | Public hostname, expiration, signing keys and scope |
| `404` | `not_found` | Route, Bucket Alias and exact object name |
| `405` | `method_not_allowed` | Use `GET` |
| `416` | `range_not_satisfiable` | File size and byte offsets |
| `422` | `unacceptable_delivery` | File format, size, dimensions, content encoding, Disposition and filename |
| `500` | `internal_error` | Proxy logs |
| `502` | `storage_failure` | Service account access and Cloud Storage availability |
| `503` | `overloaded` | Retry after the `Retry-After` interval (2 seconds) |
| `504` | `timeout` | Storage latency and image processing time |
