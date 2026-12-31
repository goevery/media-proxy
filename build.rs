fn main() {
    println!("cargo::rerun-if-changed=src/vips");

    let mut native = cc::Build::new();
    native.std("c11").extra_warnings(true);
    for (library, minimum) in [
        ("vips", "8.19"),
        ("libheif", "1.22"),
        ("libjxl", "0.7"),
        ("libwebp", "1.0"),
        ("libxml-2.0", "2.13"),
        ("zlib", "1.2.9"),
    ] {
        let package = pkg_config::Config::new()
            .atleast_version(minimum)
            .probe(library)
            .unwrap_or_else(|error| {
                panic!("install {library} >= {minimum} development files: {error}")
            });
        native.includes(package.include_paths);
    }

    native.files([
        "src/vips/vips.c",
        "src/vips/decode.c",
        "src/vips/validate.c",
        "src/vips/png.c",
        "src/vips/heif.c",
        "src/vips/svg.c",
    ]);
    native.compile("media_vips");
}
