# Image conversion fixtures

The h2c tests in `src/server/tests/conversions.rs` exercise every supported
input and output format pair offline. A missing codec is a failure.

`oriented.jpg` has two horizontal bands before EXIF orientation 6 is applied.
`alpha.png` is 96×48 with three equal vertical bands: opaque blue, half-opaque
red and transparent. `alpha.svg` draws those bands directly. The opaque
fixtures use the same bands composited over white. Compare decoded colors
inside the bands, not compressed bytes or RGB under zero alpha.

`opaque.bmp` and `alpha.ico` are valid Raw-only fixtures, not conversion
inputs. The icon wraps one otherwise supported PNG.

`animated.png`, `animated.webp`, `animated.gif` and `animated.jxl` start with a
16×8 blue frame followed by red. The AVIF, HEIC and TIFF sequences and
collections start with the three bands from `alpha.png`, then reverse them.
The collections mark the second image as primary. The second TIFF page is
half-size so a thumbnail loader could mistake it for a reduced first page.

Run these commands in this directory to recreate the locally generated
scenarios, not necessarily byte-identical files:

```sh
tmp=$(mktemp -d)
printf '%s' '<x:xmpmeta xmlns:x="adobe:ns:meta/">private-fixture-metadata</x:xmpmeta>' > "$tmp/alpha.xmp"
avifenc -j 1 -s 8 -q 95 --qalpha 100 --xmp "$tmp/alpha.xmp" alpha.png alpha.avif
cp alpha.png "$tmp/frame1.png"
vips flip alpha.png "$tmp/frame2.png" horizontal
avifenc -j 1 -s 8 -q 75 alpha.png "$tmp/frame2.png" animated.avif
avifenc -j 1 -s 8 -q 95 --cicp 1/8/6 alpha.png "$tmp/frame2.png" animated-linear.avif
python3 - "$tmp/linear.icc" <<'PY'
from pathlib import Path
import sys, zlib
png = Path('linear.png').read_bytes()
start = png.index(b'\0', png.index(b'iCCP') + 4) + 2
profile = zlib.decompress(png[start:])
Path(sys.argv[1]).write_bytes(profile[:int.from_bytes(profile[:4], 'big')])
PY
avifenc -j 1 -s 8 -q 95 --icc "$tmp/linear.icc" alpha.png "$tmp/frame2.png" animated-icc.avif
heif-enc -q 90 --sequence --fps 5 "$tmp/frame1.png" -o animated.heic
heif-enc -q 80 -A alpha.png "$tmp/frame2.png" -o multiple.avif
heif-enc -q 80 alpha.png "$tmp/frame2.png" -o multiple.heic
vips flatten alpha.png "$tmp/opaque.png" --background 255
heif-enc -q 95 "$tmp/opaque.png" -o opaque.heic
ffmpeg -y -i "$tmp/opaque.png" -pix_fmt bgr24 opaque.bmp
vips gifsave "$tmp/opaque.png" opaque.gif --keep none
vips gifsave 'animated.webp[n=-1]' animated.gif
vips tiffsave alpha.png alpha.tiff --compression deflate --keep none
vips resize "$tmp/frame2.png" "$tmp/page2.tiff" 0.5
tiffcp -c zip alpha.tiff "$tmp/page2.tiff" multiple.tiff
cjxl -d 0 alpha.png alpha.jxl
cjxl -d 0 animated.gif animated.jxl
python3 - <<'PY'
from pathlib import Path
import struct
png = Path('alpha.png').read_bytes()
header = struct.pack('<HHHBBBBHHII', 0, 1, 1, 96, 48, 0, 0, 1, 32, len(png), 22)
Path('alpha.ico').write_bytes(header + png)
for path in map(Path, ('multiple.avif', 'multiple.heic')):
    data = bytearray(path.read_bytes())
    offset = data.index(b'pitm') + 8
    assert data[offset:offset+2] == b'\0\1'
    data[offset:offset+2] = b'\0\3'  # Items 1 and 3 are color, 2 and 4 are alpha.
    path.write_bytes(data)
PY
```

`linear.png` is a 1×1 16-bit RGB PNG with channel values (32768, 16384, 8192)
and a Little CMS RGB profile (D65, sRGB primaries, gamma 1). Correct conversion
to sRGB yields approximately (188, 137, 99); just dropping the profile does not.
`animated-icc.avif` uses the same profile on the three bands. `animated-linear.avif`
expresses linear light with the track's `nclx` color properties instead.

These locally generated one-pixel inputs isolate color conversion and bit depth:

- `logluv.tiff`: libtiff, `PHOTOMETRIC_LOGLUV`, `COMPRESSION_SGILOG`,
  `SGILOGDATAFMT_FLOAT`, one contiguous XYZ pixel `(0.18, 0.18, 0.18)`.
  The decoded 18% gray patch should be near sRGB 118, not white.
- `rgb16.tiff`: libtiff, uncompressed contiguous RGB, 16 bits per sample,
  no profile. The same sample in `rgb16.jxl` is explicitly tagged sRGB.
  The low bytes distinguish taking the high byte from rounding via ICC.
- `gray16.jxl`: a single middle-gray sample with an sRGB transfer function.

```sh
printf 'P6\n1 1\n65535\n\000\377\201\000\377\001' > "$tmp/rgb16.ppm"
printf 'P5\n1 1\n65535\n\200\000' > "$tmp/gray16.pgm"
cjxl -d 0 -x color_space=RGB_D65_SRG_Rel_SRG "$tmp/rgb16.ppm" rgb16.jxl
cjxl -d 0 -x color_space=Gra_D65_Rel_SRG "$tmp/gray16.pgm" gray16.jxl
```
