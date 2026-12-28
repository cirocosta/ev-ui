# A list row from CPU to GPU

Run [todo_list](../crates/ev-ui/examples/todo_list.rs), add enough tasks to scroll, then move the list by one pixel. The row moves, its glyphs stay in the atlas, and its background still has a 6 px corner radius. Which bytes change?

```mermaid
flowchart LR
    A[CPU build and layout] --> B[Retained chunks]
    B --> F[Frame spans and slots]
    F --> M[Metal command encoder]
    F --> G[OpenGL worker]
    M --> D[Drawable texture]
    G --> W[Window back buffer]
```

## CPU work

The example uses `Ui::scroll`, a 34 px row height and a 4 px gap. At a fixed width, row `i` starts at `38 * i` in list coordinates. The example appends only, so its row indices remain stable IDs. For insertion or sorting, key each row by its data ID.

1. `App::build` declares each task. Layout resolves the row width and text bounds. The CPU shapes text and rasterizes missing glyphs into atlas pages. macOS uses Core Text and Core Graphics. Linux uses Rustybuzz and tiny-skia.
2. [Paint](../crates/ev-ui/src/paint.rs) groups nodes by origin and clip. A scroll container owns a paint unit for its children. One chunk can cover multiple rows. Paint hashes include local geometry, style, text revision and scale. Scrolling changes the unit origin, which lives outside that hash.
3. [ChunkBuilder](../crates/ev-draw/src/chunk.rs) writes background and foreground ranges into the arena. The row fill is one [32-byte instance](../crates/ev-draw/src/instance.rs). Each visible glyph bitmap gets its own quad referencing an atlas slot.
4. A [Frame](../crates/ev-draw/src/frame.rs) pairs ranges with 32-byte slots containing translation, viewport clip and opacity. Each layer draws backgrounds, images, transient `mid` instances, foregrounds, then transient `over` instances. A selection can sit behind text and a caret above it.

A warm scroll with unchanged spans can reuse every retained instance. New rows, cold glyphs and stale atlas epochs can require new work. The GPU still shades the submitted frame.

## One clipped quad

Take a 372 px wide row in a 420 x 300 logical window at 2x. These example values put the second row partly above the viewport. The slot contains the list origin minus 48 px of scroll.

```text
instance.rect = (0, 38, 372, 34)      // x, y, width, height
slot.offset   = (24, 52)               // (24, 100 - 48)
slot.clip     = (24, 100, 372, 176)    // window coordinates
scale         = 2
viewport      = (840, 600)             // device pixels
```

Both vertex shaders fetch an `(instance, slot)` pair. For the blended fill they compute, component by component,

```text
lo     = rect.xy * scale + floor(offset * scale + 0.5) = (48, 180)
size   = rect.zw * scale                               = (744, 68)
first  = max(lo - 1, clip.xy * scale)                  = (48, 200)
last   = min(lo + size + 1, (clip.xy + clip.zw)*scale) = (792, 249)
center = lo + size / 2                                 = (420, 214)
```

The 1 px outset covers antialiasing. The clip removes 20 device pixels from the top of the fill. Keep the original center and half-size for the distance calculation. Recomputing them from the clipped quad would round the cut edge. Skip fully clipped draws on the CPU. A slot with nonpositive clip width or height disables clipping.

Each instance emits a four-vertex triangle strip. For vertex ID `v`, `corner = (v & 1, v >> 1)` picks a corner of `[first, last]`. Both backends map a top-left device position `p` to `(2*p.x/W - 1, 1 - 2*p.y/H)`. The first vertex lands at approximately `(-0.886, 0.333)`.

The shader decodes the radius from sixteenths of a logical pixel. Here `r = 96 / 16 * 2 = 12` device pixels. For a borderless rounded fill, the fragment coverage is equivalent to

```text
q        = abs(p - center) - (size / 2 - r)
d        = length(max(q, 0)) + min(max(q.x, q.y), 0) - r
coverage = clamp(0.5 - d, 0, 1)
src      = vec4(rgb * alpha, alpha) * opacity * coverage
out      = src + dst * (1 - src.a)
```

Metal specializes the solid interior. For text, both shaders snap bitmap origins and extents to device pixels and sample atlas texels 1:1. Mask glyphs tint the fill by coverage. Metal can adjust mask contrast by luminance. Color glyphs carry premultiplied color.

## Buffers, render targets and presentation

| | macOS | Linux preview |
| --- | --- | --- |
| Shaders | [Metal vertex and fragment functions](../crates/ev-draw/src/metal/shader.metal) | OpenGL 4.3 [vertex](../crates/ev-draw/src/linux_egl/quad.vert) and [fragment](../crates/ev-draw/src/linux_egl/quad.frag) shaders |
| CPU to GPU | [Shared Metal buffers](../crates/ev-draw/src/metal/blocks.rs) hold arena instances. Reuse the index list when spans and layer boundaries match. Update slots for scroll. | A [two-packet handoff](../crates/ev-draw/src/linux_egl/worker.rs) feeds the GL context thread. It uploads dirty arena ranges and rewrites dynamic slot, reference and transient buffers. |
| Framebuffer | [MetalRenderer](../crates/ev-draw/src/metal/mod.rs) acquires a `CAMetalLayer` drawable late. Its `BGRA8Unorm` texture is the color attachment. Clear, draw and store in one render pass. An optional depth pass within that encoder rejects fragments behind opaque fills. | [RetainedGl](../crates/ev-draw/src/linux_egl/draw.rs) clears the default framebuffer's back buffer, or only the changed part of it. SSBO bindings 0 through 3 hold instances, slots, draw order and glyph records. Each quad group issues an instanced triangle strip draw. |
| Completion | A command buffer completion handler retires the serial protecting arena ranges and frame buffers. A separate drawable callback supplies presentation time when tracked. | The worker inserts a fence, calls `glFinish`, retires the serial and checks for a stale surface before swapping through SDL. A small change is copied to the window instead. Capture reads the back buffer before swap. There is no physical display timestamp. |

Retained geometry does not guarantee preserved framebuffer contents. Metal redraws window drawables in full. Only an eligible, completed render to the same owned offscreen texture permits [scissored damage replay](../crates/ev-draw/src/metal/damage.rs). A swap leaves the back buffer undefined, so Linux redraws all of it, except in a run of small changes such as typing or a blinking caret. Those use `GLX_MESA_copy_sub_buffer`, which [keeps the back buffer](../crates/ev-draw/src/linux_egl/damage.rs), and redraw only the changed rectangle. Drivers without the extension, frames with images, changes over half the window and the first frame after the X server exposes the window take the full path. An idle window can skip submission entirely.

During a resize, the Linux worker drops a packet that is already obsolete before drawing. If a resize overtakes a completed frame, it may still swap that frame to avoid freezing the window throughout the drag. It checks for pending image uploads, samples back-buffer edge coverage at the frame's height, and checks that the window has not been hidden since the frame's configuration. This is a best-effort coverage check, not a drawable size query or a presentation receipt; a width-only resize may leave a strip until the next frame. Capture remains pending for a frame at the current size. See [the worker's final surface check](../crates/ev-draw/src/linux_egl/worker.rs) and [the coverage probe](../crates/ev-draw/src/linux_egl/draw.rs).

## Keep the frame path bounded

- For a large or variable-height list, switch to [SurfaceView](04-surfaces.md). Publish immutable snapshots with precise changes. Keep row identity stable, increment the revision when content changes, and resolve selection by ID after reordering. The [gallery](../crates/ev-ui/examples/gallery/rows.rs) prepares rows on workers with a bounded inline fallback.
- Cache expensive declarations with `Ui::cached` only when the key covers every input the closure reads. Account for `Ui::interacted_within` so a cache hit cannot hide a click. Use palette indices for theme changes and transient draws for hover or selection.
- Schedule the next caret blink with `request_frame_at`. Wake the window when worker results arrive. Avoid polling every refresh.
- [Measure](05-testing-and-performance.md) cold preparation, warm scroll and resize separately. Compare emitted instances with submitted instances, then check GPU time and presentation gaps. Keep readback and PNG encoding out of timing runs.
