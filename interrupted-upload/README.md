# Interrupted atlas upload at 1a4e48de

These are [integration captures](https://github.com/cirocosta/ev-ui/commit/1a4e48de6a2184d7f6a0ef28de6d36c5e5ebf56f) after merging #27 and the redraw retry into #29. This run found stable upload progress. It predates the separate reset and startup fixes.

[Metal data](metal.csv) records a 16 × 16 icon behind eight 256 × 256 RGBA images at zero background quota. The icon used 1,024 bytes. Attempts 1–7 uploaded 262,144 bytes each and kept serial 1. Attempt 4 reversed the requested stripes. Attempt 8 used another 262,144 bytes and submitted serial 2. No further input was injected. Each of the nine 16 × 16 RGB samples agreed on all three paths, an offscreen Metal target, a Linux worker on Xvfb and the stock SDL launcher on Xvfb. The first eight samples had SHA256 `acaaacac1ab48cf37dbe7f72c4b329294b983a88011ed505b9fb7e3877701f50`, the final one `dbdbdb84e06cbc77303b341a72c66eb7279262ff2789d1452fd53de49dce12fb`.

The [mixed driver probe](joint.log) also started with a cold 321-glyph label. The painter scheduled the first retries and the atlas finished the rest.

| [Metal CPU intervals](metal.json) | [X11 submit to worker report](x11.json) |
| --- | --- |
| ![Metal atlas and command encoding intervals](metal.png) | ![Seven deferrals between submissions](x11.png) |

Load each JSON with `profiler load FILE.json --timeline`. Metal records named CPU stages. X11 includes time waiting for the worker. The spans answer different questions. Neither trace measures display FPS. The upload bound covers staged texture pixels. Buffer growth, slot metadata and texture-array migration can cost more.
