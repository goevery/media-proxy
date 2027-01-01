# Changelog

## 0.1.0 (2027-01-01)


### ⚠ BREAKING CHANGES

* BUCKET_ALIASES is required at startup. Delivery paths now use key:value options instead of key=value. Sign the updated paths with the existing Cloud CDN query syntax.

### Features

* add authenticated GCS reads and Raw admission control ([5d5118b](https://github.com/goevery/media-proxy/commit/5d5118b85432c9c213aa014d2cb1366008600e82))
* expose stub media delivery routes and health checks ([099ca4a](https://github.com/goevery/media-proxy/commit/099ca4a3e8cf69d7a90a8455776c55a72958b0e5))
* integrate system libvips for in-memory JPEG to WebP conversion ([706ffc7](https://github.com/goevery/media-proxy/commit/706ffc741d65ab9e845b55d9baffa727a09891f1))
* log structured origin request outcomes and workload timings ([b51a8be](https://github.com/goevery/media-proxy/commit/b51a8be4fd827c8c2f63e9fa2bc71257a6d493ad))
* parse and validate canonical delivery paths ([4601db7](https://github.com/goevery/media-proxy/commit/4601db75f4b76773a485dbf8b0dacaa2c414fdc3))
* resolve bucket aliases and dispatch authorized deliveries ([966b34a](https://github.com/goevery/media-proxy/commit/966b34a2cfdce11a573133d61bd2d4c407b7cb95))
* serve bounded JPEG-to-WebP image transformations ([56ae078](https://github.com/goevery/media-proxy/commit/56ae078c3559c40aa76b658b2052cbcaf686cb1c))
* serve only h2c and use Cloud Run TCP startup ([0c8010a](https://github.com/goevery/media-proxy/commit/0c8010af061e29e7503d88f481c6644356169142))
* stream Raw deliveries with byte ranges and conditional requests ([ad064bf](https://github.com/goevery/media-proxy/commit/ad064bff23ce9a14ca591a12c50458250667cbea))
* support 36 image conversions using the first frame or page ([5172da8](https://github.com/goevery/media-proxy/commit/5172da85c0a77579b4fc6a46a28ddff8244ac3d4))
* support static PNG and WebP inputs for WebP transformations ([ae29348](https://github.com/goevery/media-proxy/commit/ae29348ef92e4124ef9ce7f97624214fd4a19ece))
* verify Cloud CDN Signed URLs before parsing delivery paths ([8f04e72](https://github.com/goevery/media-proxy/commit/8f04e72aa1d1f05590d2f97717647f12e5158425))


### Bug Fixes

* **server:** drain HTTP/2 streams on SIGTERM before Cloud Run shutdown ([4c1cd59](https://github.com/goevery/media-proxy/commit/4c1cd591ae80601a50c512245a5860dcb8add54b))


### Performance Improvements

* skip unnecessary Raw prefix reads for 304 and 416 responses ([ece71a1](https://github.com/goevery/media-proxy/commit/ece71a1ac5b740a04dc996509316fce40cb57142))
