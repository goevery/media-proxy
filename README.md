# GoEvery Media Proxy

This is a local HTTP stub for the [Delivery contract](spec.md). It matches route
shapes only. It does not validate options or Signed URLs, access storage, or serve
media. Do not use it as a production origin.

Run `cargo run --locked` with a Rust toolchain supporting edition 2024. Run the
tests with `cargo test --locked`.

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
