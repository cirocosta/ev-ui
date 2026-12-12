# Rounded center precision controls

This supplement uses the offscreen D/E rounded-center replay. E applies `combined-from-B.patch` and `rounded-center-from-D.patch` to `8a51cc138c4a3bd686ba0cdf5ba22cc1fa155680`. The comparison ran on an Apple M6, macOS 27.2.1 build 26B131 and rustc 1.99.1.

All 46,891,008 BGRA pixels matched over 318 paired 384 by 384 captures of 80,640 tiles. The reference draws the same quads in the transient middle layer. The candidate draws them as retained backs. A plain backdrop activates depth for both. Each draw requires a new submission, the expected draw count and a completed readback.

An instrumented copy of E paints every newly eligible rounded interior magenta. It marked 9,210,365 pixels in 33,995 tiles. The reference gave the exact opaque fill color at every marked pixel. No marked pixels came from the border, square-end, partially transparent or oversized controls. This run confirms coverage of the new path independently of the byte comparison.

The sweep uses scales 0.5, 1, 1.25, 1.5, 2 and 3. Each tile exposes one edge of a rectangle with an 80-device-pixel side and a varying second extent. The cases include both axes and opposite ends, extents near the size threshold and the 2^23 precision limit, extents up to about 2^26, fractional clips, late slot translations, large offset cancellation, palette alpha 254, slot opacity 0.9995 and twelve radii. Coordinates and radii are quantized by the normal renderer.

Run the D/E replay instructions through `bash centers/build.sh` first. From the repository root, with this supplement in `.agi.local/edge-share`, run the following commands.

```bash
set -eo pipefail
bundle=.agi.local/edge-share
(cd "$bundle" && shasum -a 256 -c checksums.sha256)
d=.agi.local/center-replay/centers
cp "$bundle"/edges{.rs,.sh,_mark.sh} "$d/"
bash "$d/edges.sh"
bash "$d/edges_mark.sh"
```
