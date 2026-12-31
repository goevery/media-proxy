fn main() {
    println!("cargo::rerun-if-changed=src/vips/vips.c");
    println!("cargo::rerun-if-changed=src/vips/vips.h");

    let vips = pkg_config::Config::new()
        .atleast_version("8.19")
        .probe("vips")
        .expect("install system libvips >= 8.19 with development headers and pkg-config");
    let webp = pkg_config::probe_library("libwebp")
        .expect("install system libwebp with development headers and pkg-config");

    cc::Build::new()
        .std("c11")
        .includes(vips.include_paths)
        .includes(webp.include_paths)
        .file("src/vips/vips.c")
        .compile("media_vips");
}
