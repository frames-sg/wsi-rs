# JPEG XR reader fixture

`rgb.ppm` is an original deterministic 16×16 RGB gradient: `R = 13*x`, `G = 11*y`, `B = 7*(x+y)`. It
is covered by the repository license. `rgb.jxr` was encoded losslessly from those pixels using the
external ITU-T T.835 (2012) software 1.32; no reference source or conformance vector is vendored.

Regenerate with the ITU-T T.835 reference encoder (`jpegxr`):

```sh
jpegxr -c -q 0 -l 0 -f YUV444 -o tests/fixtures/jxr/rgb.jxr tests/fixtures/jxr/rgb.ppm
```

Tests embed the same compressed payload in synthetic CZI and tiled TIFF containers, then compare
exact decoded pixels, including TIFF edge cropping.

`fuzz/seeds/generate.py::czi_jpegxr` wraps the same payload in `rgb.czi` for pixel comparison.
The `open_wsi_bytes/czi-jpegxr.czi` fuzz seed adds the CZI extension selector.
