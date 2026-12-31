# Cloud Run: linux/amd64. Pin the single-platform manifests, not the image indexes.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:c1d567fe26771fdc8e105374fd74518b8c0b0835854e50002155f8bf0c5b3136 AS distroless
FROM docker.io/library/rust:1.101.0-slim-trixie@sha256:5766cab9a1e65b8749b2b5df663ded4c67827990eb0e0a6130e8a11e8d9302bc AS native

RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake curl g++ git jq make meson ninja-build pkg-config xz-utils \
    libdav1d-dev libexif-dev libglib2.0-dev libheif-dev libhwy-dev \
    libheif-plugin-aomenc libheif-plugin-dav1d libheif-plugin-libde265 \
    libjpeg-dev libjxl-dev liblcms2-dev libpng-dev librsvg2-dev \
    libtiff-dev libwebp-dev zlib1g-dev \
    && rm -rf /var/lib/apt/lists/*

# Cloud Run guarantees AVX2, not every instruction available on the build host.
ENV CFLAGS="-O3 -mavx2" CXXFLAGS="-O3 -mavx2" RUSTFLAGS="-C target-feature=+avx2"

# Link the SVG validator's newer libxml2 privately; librsvg keeps Debian's ABI.
RUN curl -fsSLo xml.tar.xz https://download.gnome.org/sources/libxml2/2.15/libxml2-2.15.4.tar.xz \
    && echo '98087fd181d9070724f3fbc65c7377db03038eb92bd882374daff44940138821  xml.tar.xz' | sha256sum -c - \
    && tar -xf xml.tar.xz \
    && meson setup xml-build libxml2-2.15.4 --buildtype=release --libdir=lib --default-library=static \
    && meson install -C xml-build \
    && rm -rf xml.tar.xz libxml2-2.15.4 xml-build

RUN curl -fsSLo vips.tar.xz https://github.com/libvips/libvips/releases/download/v8.19.0/vips-8.19.0.tar.xz \
    && echo 'a2eb91459bd12bbe25c5a76e186efb410f56291bec4b8939a40f80228c153464  vips.tar.xz' | sha256sum -c - \
    && tar -xf vips.tar.xz \
    && meson setup vips-build vips-8.19.0 --buildtype=release --libdir=lib --strip \
        -Dauto_features=disabled -Dmodules=disabled -Dcplusplus=false \
        -Dexamples=false -Dman=false -Dpo=false -Dtests=false -Dtools=false \
        -Danalyze=false -Dppm=false -Dqoi=false -Dradiance=false \
        -Dexif=enabled -Dhighway=enabled -Dlcms=enabled -Dzlib=enabled \
        -Dheif=enabled -Djpeg=enabled -Djpeg-xl=enabled -Dnsgif=true \
        -Dpng=enabled -Drsvg=enabled -Dtiff=enabled -Dwebp=enabled \
    && meson install -C vips-build \
    && ldconfig \
    && rm -rf vips.tar.xz vips-8.19.0 vips-build

# Warm Cargo from the manifests alone. Remove the placeholder artifacts in the
# same layer so Cargo must compile the real build.rs and binary on every miss.
FROM native AS dependencies
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cp src/main.rs build.rs \
    && cargo build --release --locked \
    && cargo clean --release --locked -p media-proxy

# Stop registry cache exports here, before copying any application source.
FROM dependencies AS ci-dependencies
ENV CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
RUN rustup component add rustfmt clippy \
    && cargo test --locked --no-run \
    && cargo clippy --locked --all-targets \
    && cargo clean --profile test --locked -p media-proxy

FROM dependencies AS build
COPY build.rs ./
COPY src/ src/
RUN cargo build --release --frozen && cp target/release/media-proxy /media-proxy

# libheif loads codecs at runtime. Include the plugins and their own dependencies.
RUN --mount=from=distroless,source=/usr/lib/x86_64-linux-gnu,target=/base \
    set -eu; \
    plugins=/usr/lib/x86_64-linux-gnu/libheif/plugins; \
    mkdir -p /libs/libheif/plugins; \
    cp "$plugins"/*.so /libs/libheif/plugins/; \
    ldd /media-proxy "$plugins"/*.so > /deps; \
    awk '/=> \// {print $3}' /deps | sort -u | while read -r lib; do \
        if [ ! -e "/base/${lib##*/}" ]; then cp -L "$lib" /libs/; fi; \
    done

FROM distroless AS app
COPY --from=build /libs/ /usr/lib/x86_64-linux-gnu/
COPY --from=build /media-proxy /media-proxy
USER 65532:65532
# Keep native decoder warnings about untrusted inputs out of Cloud Run logs.
ENV VIPS_WARNING=0 LISTEN_ADDR=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/media-proxy"]

# Run the offline codec and HTTP tests against exactly the libraries we ship.
FROM ci-dependencies AS test-build
COPY build.rs ./
COPY src/ src/
COPY test/fixtures/ test/fixtures/
RUN cargo fmt --check \
    && cargo clippy --frozen --all-targets -- -D warnings \
    && cargo test --frozen --no-run --message-format=json-render-diagnostics > artifacts.json \
    && cp "$(jq -r 'select(.executable).executable' artifacts.json)" /tests

FROM app AS verify
COPY --from=test-build /tests /tests
RUN ["/tests"]

FROM app AS release
