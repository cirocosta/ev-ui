# ev-draw

Retained 2D renderer for [EV UI](https://github.com/cirocosta/ev-ui). Applications use `ev_ui::draw`.

The CPU shapes text, caches glyphs in an atlas and packs rectangles and glyphs into 32-byte instances. A frame pairs retained instances with per-draw offsets, clips and opacity. Scrolling can move a chunk without rewriting its instances.

Metal on macOS and OpenGL 4.3 on Linux expand each instance into a quad and compute coverage in the fragment shader. See [a list row from CPU to GPU](https://github.com/cirocosta/ev-ui/blob/main/docs/rendering.md).
