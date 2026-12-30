# GoEvery Media Proxy

This is a local HTTP stub for the [Delivery contract](spec.md). It matches route
shapes only. It does not validate options or Signed URLs, access storage, or serve
media. Do not use it as a production origin.

Build with Rust 2024, a C compiler, `pkg-config` and system libvips 8.19 or
newer (including development headers, JPEG, WebP and ICC support). Cargo compiles
[the C wrapper](src/vips/vips.c) and links it against system libvips. No separate
C build is needed.

Run `cargo run --locked` to start the stub and `cargo test --locked` to run the
tests.

The proxy reads `LISTEN_ADDR` once at startup. If unset, it listens on
`127.0.0.1:8787`. If set, it must contain an IP address and port, such as
`[::1]:9000`. An empty or invalid value prevents startup.

| GET path | Stub response |
| --- | --- |
| `/{alias}/{object}/raw` | `501 Not Implemented` |
| `/{alias}/{object}/raw/{options}` | `501 Not Implemented` |
| `/{alias}/{object}/image/{options}` | `501 Not Implemented` |
| `/livez` | `200 OK` |
| `/readyz` | `503 Service Unavailable` until media delivery is implemented |

For example, `GET /photos/cGhvdG8uanBn/image/width=320,format=webp` returns
`{"error":"not_implemented"}`. Unknown GET paths return `404`. Other methods,
including `HEAD`, return `405` with `Allow: GET`.

## Local image processing

[The `vips` module](src/vips.rs) initializes libvips before Tokio starts. Its
synchronous `vips::jpeg_to_webp(&jpeg, 320, 240)` operation borrows the input,
fits the oriented image within both bounds without enlarging it, and returns
Rust-owned WebP bytes and the actual dimensions. It is not wired to HTTP.

Run `cargo test --locked vips::` to exercise the integration without storage or a
running server. The 10 MiB output limit bounds the result, not the WebP encoder's
internal allocations.
