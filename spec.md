# GoEvery Media Proxy

The proxy lets a Signing Application share private media without making a bucket public, exposing storage credentials or routing every byte through the application. A **Delivery** either streams a **Raw** file unchanged or applies an **Image Transformation** on demand.

Support one deployment: a global external Application Load Balancer with Cloud CDN routes requests through a serverless network endpoint group (NEG) to Cloud Run. The proxy reads private objects from Google Cloud Storage (GCS). Complete the [infrastructure proof of concept](#infrastructure-proof-of-concept) before implementing media delivery.

See the [glossary](GLOSSARY.md) and the decisions on [native authorization](docs/adr/0001-native-cloud-cdn-authorization.md), [origin validation](docs/adr/0002-independent-origin-signature-validation.md) and [path-based Delivery options](docs/adr/0003-path-based-delivery-options.md).

## Responsibilities

- **Signing Application:** selects a Delivery or a scope of Deliveries, decides who receives access and for how long, and issues a Signed URL.
- **Cloud CDN:** validates signed requests at the edge and can reuse a cached Representation across authorized requests. A cache hit need not reach the proxy.
- **Media proxy:** independently authorizes every media request it receives, resolves the Bucket Alias, reads private storage and enforces the Delivery contract. It is stateless and has no persistent media cache or database.
- **Operator:** provisions keys, bucket access and the public hostname. The operator controls CDN and load balancer policies separately from proxy configuration.

## Delivery URLs

Media requests use `GET` on one configured public HTTPS hostname. Build the canonical path **before** signing. The query string is reserved for Cloud CDN authentication.

```text
/{alias}/{object}/raw
/{alias}/{object}/raw/{options}
/{alias}/{object}/image/{options}
```

| Component | Rule |
| --- | --- |
| `alias` | Stable, configured Bucket Alias matching `[a-z][a-z0-9-]{0,62}` in full. It is not a physical bucket name supplied by the requester. |
| `object` | Unpadded Base64URL of the entire UTF-8 GCS object name, in one segment. Preserve the exact name; never normalize it as a filesystem path. |
| `options` | A single comma-separated list of `key:value` pairs in the order below. Use literal colons and commas, with no whitespace or trailing comma. Omit absent options and their separators. |

| Order | Option | Applies to | Meaning |
| --- | --- | --- | --- |
| 1 | `width` | Image | Optional positive integer upper bound in pixels. |
| 2 | `height` | Image | Optional positive integer upper bound in pixels. |
| 3 | `format` | Image | Required: `jpeg`, `png`, `webp` or `avif`. |
| 4 | `disposition` | Both | Optional: `inline` or `attachment`. Omission lets the proxy choose. |
| 5 | `filename` | Both | Unpadded Base64URL of a complete UTF-8 filename, not just a stem. |

Use lowercase option names and enumerated values, and write dimensions in decimal without leading zeros. Reject noncanonical paths rather than redirecting: no duplicate, unknown, reordered or redundant options, alternate format tokens such as `jpg`, or empty option segments. An explicit Disposition is a requirement, not an alternative spelling of the automatic choice. No application query parameters, format negotiation or per-URL quality settings.

Examples below show paths **without** the required authentication query. The first three refer to `users/123.jpg`; the last offers `2026/q1.pdf` as `report 2026.pdf`.

```text
/photos/dXNlcnMvMTIzLmpwZw/raw
/photos/dXNlcnMvMTIzLmpwZw/image/format:jpeg
/photos/dXNlcnMvMTIzLmpwZw/image/width:320,height:240,format:webp
/invoices/MjAyNi9xMS5wZGY/raw/disposition:attachment,filename:cmVwb3J0IDIwMjYucGRm
```

## Authorization

Follow the [native Cloud CDN signing protocol](https://docs.cloud.google.com/cdn/docs/using-signed-urls), including parameter order, case and encoding. There are two ways to grant access:

- **Full URL:** sign the complete public URL through `?Expires=…&KeyName=…`. This grants one exact Delivery, including its presentation options.
- **URL prefix:** sign only `URLPrefix=…&Expires=…&KeyName=…`. `URLPrefix` is the Base64URL encoding of the public scheme, hostname and optional path prefix. Match the decoded prefix textually against the requested URL, not the decoded GCS object name. End prefixes at a `/` boundary when granting a subtree. A prefix ending in `/photos/dXNlcnMvMTIzLmpwZw/image/` allows every supported transformation of that file, not just thumbnails. It excludes `/raw` but does not prevent full-resolution conversion.

`Expires` is a Unix timestamp in seconds and must be in the future. `KeyName` selects one of up to three active keys. Append `&Signature=…` using Cloud CDN's encoding. The unpadded encoding rule for object names and filenames does **not** redefine the signing protocol. Every trusted signer can authorize every configured Bucket Alias.

Reject unsupported methods with `405` first. For every `GET`, verify the public hostname, named key, signature, expiration and scope against the original request before parsing the Delivery path, resolving a Bucket Alias, reading GCS or honoring conditional headers. Return `403` for missing, expired, invalid or unverifiable grants even if the path is malformed, unknown or unacceptable. Only authorized requests can receive path-specific `400`, `404` or `422` responses.

Treat `x-client-request-url` as untrusted: both Cloud CDN and the recipient can supply it. Accept a single independently valid Signed URL only when its hostname and path match the actual Delivery and its signature covers that Delivery. Reject duplicate headers and conflicting credentials.

Anyone holding a Signed URL can reuse it until it expires. Revoking application access does not revoke the link. The Signing Application must set expiration to cover the expected download or playback duration, including time before the recipient starts. After expiration, retries, seeks and other new requests require a new Signed URL.

Check expiration at the start of each request the proxy receives, including each CDN-generated range fill. Do not stop an authorized origin response solely because the link expires. A single recipient download can require multiple origin requests, so completion after expiration is not guaranteed.

### Signing test vectors

These are offline fixtures, not live credentials. Use the 16 bytes `000102030405060708090a0b0c0d0e0f` (hex), key name `test` and Unix expiration `1700000000`. For each case, compute HMAC-SHA1 over the first line exactly, without a newline, and Base64URL-encode the result as shown on the second line. Use a clock before expiration for positive validation tests.

Full URL:

```text
https://media.example.com/photos/dXNlcnMvMTIzLmpwZw/image/width:320,format:webp?Expires=1700000000&KeyName=test
Ga8KrhnNoGG65sMdtCWEg6NJbOo=
```

Prefix `https://media.example.com/photos/dXNlcnMvMTIzLmpwZw/image/`:

```text
URLPrefix=aHR0cHM6Ly9tZWRpYS5leGFtcGxlLmNvbS9waG90b3MvZFhObGNuTXZNVEl6TG1wd1p3L2ltYWdlLw==&Expires=1700000000&KeyName=test
q6bGNqih-1fg91TMUel7eimmjlI=
```

For the prefix case, append the signed query to a matching Delivery URL. Changing `width:320` to `width:640` must invalidate the full-URL signature but remain in scope for the prefix signature.

## Storage and consistency

- Authenticate to GCS with Application Default Credentials. Grant the runtime identity read access to known objects (`storage.objects.get`); serving media does not require listing or writing objects.
- Identify a Raw file by Bucket Alias and object name. Never repurpose an alias for unrelated content: existing grants would still address that alias. Prefer immutable object names when recipients must see a specific version.
- Normally issue one GCS media read, without a preliminary metadata lookup. Reuse the first response's generation if further reads are necessary, for example to identify a file during a mid-file range request. Use [generation preconditions](https://docs.cloud.google.com/storage/docs/request-preconditions) or a generation-qualified read; never combine versions. Do not persist or require a public generation across requests.
- Treat bytes and metadata as untrusted. Reject non-identity `Content-Encoding` to avoid [GCS decompressive transcoding](https://docs.cloud.google.com/storage/docs/transcoding) changing the bytes or ignoring ranges. A compressed archive stored as an ordinary file without that encoding remains eligible for Raw delivery.

## Presentation

For Raw delivery, identify content with `infer` using at most the first 4 KiB. Inspect the existing stream when possible. If the requested range lacks the necessary bytes, a separate prefix read must use the same generation and must not add bytes to the requested range. Do not trust the extension, GCS `Content-Type` or stored `Content-Disposition`. Identification is not validation or sanitization. Set `Content-Type` from the identified type or the output encoder, and send `X-Content-Type-Options: nosniff`.

The following media are eligible for inline display by default:

| Category | Formats |
| --- | --- |
| Images | JPEG, PNG, WebP, AVIF, GIF |
| Video | MP4, WebM, MOV |
| Audio | MP3, M4A, AAC, Ogg, WAV, FLAC |
| Documents | PDF |

- **Omitted Disposition:** offer eligible media inline and everything else as an attachment. Use `application/octet-stream` when identification is inconclusive.
- **Explicit `attachment`:** offer any Representation as a download.
- **Explicit `inline`:** require eligibility or return `422`. Never display HTML, Raw SVG or unidentified content inline. A PDF is delivered unchanged to the viewer, not rendered or sanitized by the proxy.

Generate `Content-Disposition` independently of storage metadata. Validate custom filenames, reject path components and header injection, and reject extensions incompatible with the requested transformation format. When no filename is supplied, derive a safe name from the last component of the decoded object name. Replace the extension for transformed output or supply a missing extension when the type is known. Use a safe fallback if necessary. Support international names via [RFC 6266](https://www.rfc-editor.org/rfc/rfc6266#section-4.3) and [RFC 8187](https://www.rfc-editor.org/rfc/rfc8187#section-3.2.1).

## Raw delivery

Stream with backpressure and bounded buffers, without a proxy-level file size or total transfer time limit. Infrastructure limits still apply. Raw delivery is independent of image processing and preserves every frame and page.

| Authorized `GET` | Response |
| --- | --- |
| Full file | `200` with the unchanged bytes. |
| One satisfiable range (`bytes=10-99`, `bytes=10-` or `bytes=-100`) | `206` with exactly the requested portion and a `Content-Range` including total size. |
| Unsatisfiable single range | `416` with `Content-Range: bytes */{size}`. |
| Multiple ranges | Ignore the range request and serve the full Representation. |
| Matching `If-None-Match`, or unmodified since `If-Modified-Since` when no `If-None-Match` is present | `304` without a body. Evaluate before ranges. |
| `If-Range` with a range | Honor the range only if the validator matches; otherwise return the full `200` response. |

For `200` and `206`, provide `Accept-Ranges: bytes`, accurate `Content-Length`, `Last-Modified` and a strong `ETag` tied to object identity and generation. Follow [HTTP conditional request semantics](https://www.rfc-editor.org/rfc/rfc9110#section-13). After committing headers, terminate a failed stream rather than appending an error body or attempting transparent recovery.

## Image Transformations

| Phase | Inputs added | Outputs | Required pairs |
| --- | --- | --- | --- |
| 1 | JPEG, PNG, WebP, AVIF | JPEG, PNG, WebP, AVIF | 16 |
| 2 | HEIC, GIF, TIFF, JPEG XL, static SVG | Same four raster formats | 20 additional, 36 total |

Produce one static Representation. For raster animations, use the first displayed frame on its canvas. For multipage images and collections, select page zero, even if a later page is smaller or marked as primary.

Validate the container and decode the selected image with an allowed decoder. Reject malformed or unsupported inputs. Never substitute a later frame, another page or Raw delivery on failure. BMP and ICO are Raw-only, even when an ICO contains a single PNG.

- **JPEG:** Require a single datastream ending at the object boundary. A thumbnail embedded in a metadata segment is not a second image.
- **PNG:** Require valid chunk checksums and a single datastream ending at the object boundary. For APNG, validate frame control, order and bounds. A separate default image is not the first frame.
- **WebP:** Require one complete RIFF container with either a single image bitstream or a declared animation with framed image data.
- **AVIF and HEIC:** Distinguish image collections from timed image sequences. Read the first frame from the image sequence, not its optional poster. Video tracks are not supported.

1. Correct EXIF orientation before sizing. Fit within the requested width and/or height while preserving proportions. Never crop, pad, stretch or enlarge raster images. Without dimensions, retain the oriented raster dimensions.
2. Normalize colors to sRGB before stripping embedded color profiles and unnecessary metadata. Preserve transparency where supported; composite onto white for JPEG.
3. Always re-encode, even when the requested format and dimensions match the input. Ignore `Range` for transformations and do not generate transformed-image validators in Phase 1. Return the actual dimensions in `X-Result-Width` and `X-Result-Height`, without extra Raw metadata headers.

SVG needs at least one requested dimension and may render above its intrinsic size. Check intrinsic dimensions and pixel count before fitting. Rasterize directly at the fitted size without external resources, scripts, animation or a Raw SVG fallback.

### Initial server-controlled encoding profiles

| Format | Default |
| --- | --- |
| JPEG | Quality 80 |
| PNG | Lossless, compression level 6 |
| WebP | Lossy, quality 79, effort 4 |
| AVIF | Lossy, quality 63, favor faster encoding |

### Transformation limits

| Limit | Default |
| --- | ---: |
| Raw input bytes | 32 MiB |
| Input pixels | 50,000,000 |
| Input width or height | 16,384 px |
| Requested and resulting width or height | 8,192 px |
| Encoded output bytes | 10 MiB |

Apply the input byte limit to the whole object. Check input dimensions and pixels before resizing, including the canvas and any coded padding, not the sum of all frames or pages.

There is no separate output megapixel limit. An 8,000 × 6,000 input can be converted at full resolution; a 12,000 × 4,000 input needs resizing to fit the output dimensions. Both must also meet the byte limits. Reject over-limit results before committing a success response; do not silently resize further or lower quality.

### libvips execution

Local benchmarks showed that shrink-on-load and buffer ownership mattered more than binding choice. Rust supplies the compressed input, Image Transformation and limits through a safe API and owns the bounded output. Native C code identifies and validates the input, coordinates decoding and SVG rasterization, fits the image, converts colors and encodes with system libvips.

- Initialize once before starting workers. Disable the operation cache so cached operations cannot outlive borrowed inputs.
- Check input dimensions and pixel count before allocating a pixel canvas. The libvips 8.19 WebP loader allocates a canvas during header inspection, so use libwebp to check WebP dimensions first.
- Borrow the compressed input through lazy evaluation, keep decoded pixels native, and shrink on load when the decoder supports it.
- Encode into a bounded target that rejects writes beyond the output limit. Hand the completed buffers to HTTP without another full-buffer copy.
- Measure peak memory and thread counts under deployment limits. WebP can buffer the full output internally, and AVIF decoders can spawn threads independently of libvips concurrency.

## Runtime and operations

Ship one Rust container using Tokio, Hyper response bodies and `h2` for per-stream HTTP/2 flow control. Configure Cloud Run for [end-to-end HTTP/2](https://docs.cloud.google.com/run/docs/configuring/http2). The container accepts only cleartext HTTP/2 (`h2c`), independently of the recipient’s HTTPS protocol. The PoC confirmed that this preserves `Content-Length` for streams larger than 32 MiB, which failed on Cloud Run’s HTTP/1 port.

Bound admission with semaphores and use Tokio's `spawn_blocking` to run image processing off the asynchronous HTTP workers. All formats, including SVG, run in process. The blocking pool is shared, not a process sandbox. A native crash or excessive memory use can terminate the instance.

Validate the static UTF-8 SVG subset before calling the libvips SVG memory loader. Allow only local fragment references, provide no base URI and keep librsvg's safety limits enabled. Exclude DTDs, processing instructions, text elements, embedded images and stylesheets. Feed the rendered image directly to the same encoders as raster inputs.

Configure the service through environment variables. `BUCKET_ALIASES` and `SIGNING_KEYS` each require a nonempty list of comma-separated `key:value` pairs, without duplicate keys, whitespace or a trailing comma. Validate the public hostname, Bucket Alias mappings, named keys, encoding profiles and limits at startup. Fail startup on malformed configuration, invalid keys or inconsistent limits. Changes require restart or redeployment, not a management API or hot reload.

### Configurable per-instance defaults

| Setting | Default |
| --- | ---: |
| Active Raw streams | 64, no waiting queue |
| Active Image Transformations | 2 |
| Waiting Image Transformations | 64 |
| Maximum queue wait | 10 s |
| Image Transformation deadline from admission through response writing | 30 s |
| libvips concurrency per image | 1 |
| Raw GCS connection / initial response headers | 5 s / 15 s |
| Raw GCS read inactivity / client write inactivity | 30 s / 30 s |
| `Retry-After` on saturation | 2 s |

Keep Raw and transformation capacity independent. Admit transformations before downloading inputs; queued requests hold no image buffers. Return `503` with `Retry-After: 2` when capacity and any waiting allowance are exhausted. For Raw delivery, time client write inactivity only while response bytes are ready but HTTP/2 flow control prevents sending them. Any progress on that stream restarts the timer. On expiry, reset only that stream, cancel its GCS read and release its permit. Do not count downstream backpressure toward GCS read inactivity.

Start one absolute deadline at admission, after the queue wait. GCS download, decoding, encoding and writing the response share that deadline. Write progress does not reset it. If the deadline expires before sending headers, return `504`. Otherwise, terminate the unfinished response stream without appending an error body.

Hold the transformation permit until native work has stopped and the encoded response buffer has been released. A slow write can retain a permit, not a blocking thread. A timeout or disconnect does not forcibly stop a running native operation. These limits bound concurrency, not total process memory.

### HTTP errors

For errors detected before sending headers, return a small JSON body with a stable machine-readable code, for example `{"error":"unsupported_image_format"}`. Do not expose physical bucket names, credentials, request URLs or internal diagnostics. Infrastructure-generated errors can differ.

| Status | Meaning |
| --- | --- |
| `400` | Malformed or noncanonical Delivery URL |
| `403` | Missing, expired or invalid authorization |
| `404` | Unknown route, unknown Bucket Alias or missing object |
| `405` | Unsupported method |
| `416` | Unsatisfiable byte range |
| `422` | Unsupported or unacceptable Delivery, including ineligible inline media or an invalid or over-limit transformation |
| `500` | Unexpected internal failure, such as a transformation worker failing to return a result |
| `502` | Unexpected storage failure |
| `503` | Capacity exhausted or queue wait expired |
| `504` | Upstream or Image Transformation deadline exceeded before sending headers |

### Startup and logging

Validate configuration and initialize libvips before binding the listening socket. Exit on failure. Use Cloud Run’s [TCP startup probe](https://docs.cloud.google.com/run/docs/configuring/healthchecks) without separate liveness or readiness probes. The proxy exposes no health endpoints.

Register the `SIGTERM` handler before listening. On `SIGTERM`, close the listener, abandon incomplete handshakes and initiate graceful HTTP/2 shutdown (`GOAWAY`). Allow up to 9 seconds total for in-flight streams to finish, leaving 1 second for process exit within [Cloud Run’s shutdown window](https://docs.cloud.google.com/run/docs/container-contract#instance-shutdown). Stalled streams and blocking image work must not delay exit beyond that window.

Emit one [Google Cloud structured log](https://docs.cloud.google.com/logging/docs/structured-logging.md.txt) JSON object per line to stdout. Use `severity` and `message` with an explicit allowlist of additional fields. Never log Signed URLs, query strings, object names, filenames, credentials or raw upstream diagnostics, including in errors.

Log successful startup at `NOTICE`, connection failures at `WARNING` and fatal errors at `CRITICAL`. Report fatal errors before exiting, even if startup failed before logging initialization. Runtime logging is best effort: bound the queue, keep serialization and stdout writes off async workers, and drop events rather than delaying a Delivery. Include the number of lost entries as `dropped_logs` on the next successful runtime write.

Submit one summary when each accepted origin stream finishes or stops, not when the handler returns a response. Include `operation` (`raw` or `image`) only after authorization and dispatch. Include workload timings, sizes and output format as applicable.

- Restrict `httpRequest` to known request methods, `protocol` (`HTTP/2`), total `latency` from acceptance and `status` only after HTTP/2 accepts the headers. Omit `requestUrl` and `responseSize`.
- Record `headers_ms` from acceptance to committed headers and `write_wait_ms` as cumulative time blocked on HTTP/2 capacity, including the final wait on a reset or timeout. Omit both before commitment. Count only body bytes accepted by HTTP/2 in `response_bytes`, including error bodies. This does not prove recipient receipt.
- For Raw, count storage read attempts in `storage_reads`, including failed, cancelled, generation-pinned and empty-object fallback reads. Report zero for admission rejection. For `200` and `206`, accumulate `body_wait_ms` only while waiting for response frames after headers. This is not pure GCS latency and must not include HTTP/2 capacity waits.
- For Image Transformations, record the requested `output_format`, time waiting for admission (`queue_ms`, zero for an immediate decision), input download (`download_ms`) and time awaiting the blocking worker (`processing_ms`, including scheduling). Record `input_bytes` only after a complete download. On successful processing, include the decoder-selected `input_format` and actual `result_width` and `result_height`, even if writing later fails.
- Stop timing the active stage on error, timeout or cancellation. Omit unreached stages and unavailable results. Never wait for detached native work to finish before submitting the summary.
- Record the actual `outcome` and a controlled `reason` for non-success. Distinguish Raw saturation, a full image queue and queue expiry; storage and transformation timeouts; and input, processing and output limits without changing public error codes. Use `completed` for success, `rejected` for client errors or saturation, `failed` for origin failures, `cancelled` for peer cancellation and `interrupted` for other failures after headers. Stream termination takes precedence over the intended response without changing the committed status.
- Use `INFO` for success, expected client errors and cancellations, `WARNING` for saturation, timeouts and interrupted transfers, and `ERROR` for unexpected origin failures.
- From a single valid version `00` W3C `traceparent`, copy only the trace ID into `logging.googleapis.com/trace` and the sampled bit into `logging.googleapis.com/trace_sampled`. Omit both fields for missing, duplicate, unsupported or malformed context. Trace context must not affect authorization, Delivery or whether to log.

## Caching and deployment

The proxy sends `Cache-Control: private, no-store` to recipients. Cloud CDN's [signed-request caching](https://docs.cloud.google.com/cdn/docs/using-signed-urls) is separate from browser caching and Signed URL expiration. A five-minute grant can populate an entry reusable by another authorized request after the first grant expires. Changing encoding profiles does not change the URL; cached output may survive a rollout until refresh or operator invalidation.

Send `Vary: Origin` on every media response, even when the request has no `Origin` header. The load balancer owns CORS grants. Without `Vary`, the PoC showed that Cloud CDN could reuse the first website’s grant for another website. With `Vary`, each tested origin and the absent-header case had separate cache entries.

The following are **infrastructure recommendations**, not proxy features:

- Use a dedicated media hostname isolated from application authentication cookies. Restrict direct origin access; do not rely on ingress restrictions alone for authorization.
- Start with one-hour signed response freshness and negative caching disabled. In the PoC with 30-second freshness, a signed `404` did not hide a subsequent upload: the same Signed URL returned `200` 1.48 seconds after the `404`. This does not guarantee immediate visibility when replacing a cached success. Manage key rotation and cache invalidation outside the proxy.
- Leave CORS disabled by default. When enabled, restrict browser reads to an explicit origin allowlist at the load balancer. Never allow `*` or credentialed CORS. Configure preflights, methods and exposed response headers there, including the result dimensions. Verify behavior on cache hits.
- Keep load balancer request logging disabled. Exclude the proxy’s [automatic Cloud Run request logs](https://docs.cloud.google.com/run/docs/logging) from sinks that would retain or export them, including `_Default`. In the PoC, these logs contained media paths even on rejected requests. Keep sanitized application logs. Application log redaction alone cannot protect private identifiers or credentials in infrastructure logs.

## Verification

### Infrastructure proof of concept

Use a disposable diagnostic origin in `every-media-proxy-poc` with the same deployment as the proxy. Manage all PoC infrastructure changes through Terraform. On any failure, including a permissions failure, stop and report it; do not bypass Terraform or work around the failure.

| Experiment | Evidence required |
| --- | --- |
| Startup and transport | Verify TCP startup with an h2c-only container. Confirm HTTP/1.1 and HTTP/2 clients both reach the origin over HTTP/2 on cache misses. |
| Origin authorization | Observe the URL and headers delivered for full and prefix grants, including `x-client-request-url`. Verify how client-supplied or duplicate headers are handled and that signed evidence can be bound to the actual Delivery. |
| Cache sharing and isolation | Different valid signatures can reuse the same Delivery. Expired, invalid, out-of-scope and unsigned requests cannot obtain it. Verify client cache headers independently of edge freshness. |
| CORS | Check preflights and exposed headers. Alternate two allowed origins, a disallowed origin and requests without `Origin` against the same Signed URL. Only allowed origins may receive a matching CORS grant, on both misses and hits. |
| Negative caching | Request a missing object with a valid Signed URL, upload it, then retry immediately. Verify that the first `404` does not hide the new object. |
| Streaming and revalidation | Exercise files larger than 32 MiB, full and partial responses, seeks, CDN-generated range fills, conditional requests and `304`. Verify lengths, validators and authorization context on origin requests. |
| Expiration during transfers | Verify that expired retries and new range requests return `403`. Observe full and partial downloads across expiration and compare a paused range download with a grant that remains valid. |
| Privacy | Inspect which URL components reach load balancer, CDN and Cloud Run logs, including on cache hits. |

The PoC verified independent validation for both grant types, including CDN-generated fills and revalidations. On a warm Delivery, two valid signatures shared a response. Unsigned, expired, invalid and out-of-scope requests each returned `403` between confirmed hits. A valid matching Signed URL in a client-supplied header authorized only the matching Delivery; the header did not establish provenance.

With backend request logging disabled, there were no load balancer or CDN request logs to inspect. Cloud Run’s automatic logs included media paths but no signing query parameters in the observed requests. This does not establish redaction if edge logging is enabled.

In the PoC, 18 identical 4 KiB range requests across six TLS connections triggered four [Cloud CDN range fills](https://docs.cloud.google.com/cdn/docs/caching#requests-initiated-by-cloud-cdn) of about 2 MiB each. Every client response included `Age`. Measure origin traffic directly when sizing Raw capacity; neither `Age` nor a previous fill guarantees reuse of the requested bytes.

In the PoC, a cold full download completed across expiration, but an active range download stopped after about 5 MiB. Cloud Run recorded five successful CDN fills and no origin request after expiration. With a three-minute grant and a slightly longer pause, the range download completed. These observations do not establish why the first stream stopped.

Verify each behavior independently. If the deployment cannot support independent origin validation, revisit the design rather than accepting unverifiable requests.

### Release criteria

- Publish only the tested `linux/amd64` image for the GitHub release commit and Cargo version. Keep version tags immutable. If the verified image is unavailable, fail publication rather than rebuilding or substituting another commit. Publishing does not deploy the proxy.
- Publish runnable Signing Application examples and interoperability vectors. Test canonical paths, distinct object names, full and prefix scope, expired and tampered URLs, and denial before Delivery parsing or storage access.
- Exercise the HTTP contract for Raw and transformed Deliveries, including presentation, ranges, validators, generation changes, streaming interruptions, backpressure, deadlines, queue saturation and log privacy.
- Test the distributable container against every input/output pair for the supported phase. Missing codecs fail verification rather than skipping tests. Use distinct frames and pages to verify the selected pixels and static output. Include malformed and over-limit inputs.
- Assert format, dimensions, orientation, transparency, metadata removal and relevant headers. Compare decoded images against references with appropriate visual tolerances, not byte equality across codec upgrades. Benchmark quality, size, latency, memory and burst behavior before finalizing production defaults.

## Out of scope

Other storage providers or CDNs, arbitrary remote URL fetching, uploads and storage management, application sessions or custom authorization, signed cookies, a signing endpoint, language-specific SDKs, persistent state, `HEAD`, `/info`, automatic format negotiation, animated or multipage output, frame or page selectors, PDF rendering or sanitization, and an application cache-invalidation API.
