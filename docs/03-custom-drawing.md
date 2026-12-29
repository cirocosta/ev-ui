# Draw custom content

A chart, canvas or editor can share a window with ordinary widgets. Reserve space using the toolkit's layout, then draw into that space. The rest of the application does not need to know how your geometry is generated.

```mermaid
flowchart LR
    B[Reserve in build] --> I[Remember scoped ID]
    I --> P[Get current rectangle in paint]
    P --> D[Submit drawing with viewport clip]
```

This complete macOS example paints a blue rectangular swatch. The first-window guide shows how to create an application; replace its `main.rs` with this code.

```rust
use ev_ui::draw::{color::Rgba, frame::Slot, geom::Point, instance::Instance};
use ev_ui::{App, Context, Id, PaintCx, Role, Sizing, Style, Ui, WindowConfig};

#[derive(Default)]
struct Swatch {
    swatch: Option<Id>,
}

impl App for Swatch {
    fn build(&mut self, ui: &mut Ui) {
        let page = Style::column().grow().pad(16.0).fill(ui.theme().background);
        ui.container(Id::new("page"), &page, |ui| {
            self.swatch = Some(
                ui.reserve(
                    Id::new("swatch"),
                    Role::Image,
                    Sizing::GROW,
                    Sizing::Fixed(64.0),
                )
                .id(),
            );
        });
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let Some(id) = self.swatch else { return };
        let (Some(rect), Some(clip)) = (cx.rect(id), cx.visible_rect(id)) else {
            return;
        };
        let frame = cx.frame();
        let slot = frame.slot(Slot::new(Point::new(0.0, 0.0), clip, 1.0));
        frame.mid(Instance::quad(rect, Rgba::hex(0x3A74D8FF).into()), slot);
    }
}

fn main() -> Result<(), String> {
    WindowConfig::default().run(|_| Swatch::default(), Context::system_theme)
}
```

`reserve` returns a response carrying the ID within its actual scope; that is the ID to keep. `rect` describes the full layout rectangle, while `visible_rect` describes its visible intersection. Place the swatch in the first rectangle, clip with the second. Never resize the geometry just because its viewport got smaller. If the visible rectangle is absent, skip the draw: an empty clip in a slot means **no clipping**, not invisibility.

The swatch submits a transient quad. More detailed geometry can use the other [drawing instances](../crates/ev-draw/src/instance.rs). For content that is expensive to regenerate, keep a retained [draw chunk](../crates/ev-draw/src/frame.rs) and adjust its slot's placement, clip or opacity as the viewport moves. Indexed paints let theme palette changes avoid rebuilding retained geometry. The actual reuse boundary is draw content, not your application data model.

Custom drawing inside a floating layer belongs in `App::paint_float`: it runs after that layer's own nodes, unlike `App::paint` which runs underneath floating layers.

## Animate geometry

The [checklist](../crates/ev-ui/examples/spring_list/checklist.rs) precomputes
the direction, speed, delay and size of 4,096 sparks once per window. On the CPU,
[`Seed::sample`](../crates/ev-ui/examples/spring_list/checklist/particles.rs)
solves for position under gravity and linear drag at the particle's age and
10 ms earlier in simulation time. The burst clock runs at 1.18× real time.
That shortens the burst to 606 ms while preserving each trajectory and
keeping trail length independent of the display refresh rate. Undo samples
the path in reverse around the moving checkbox.

`App::paint_float` submits each trail as an `Instance::segment` in a
`floating_decoration` above the rows. A zero-length trail becomes a disk.
The layer accepts no input, so a second click can reverse the row mid-flight.

The [dial](../crates/ev-ui/examples/spring_list/checklist/dial.rs) spring
sets the length of the lit arc. Comet travels a fraction
`1 - exp(-10t)` of that arc in `t` seconds, starting at the opposite end
on undo. A Gaussian centered on the head brightens nearby ticks. The tail
tapers over 36 segments and fades out within 550 ms. Within each layer,
`frame.mid` puts the glow below the strokes submitted with `frame.over`.

The GPU computes stroke coverage and shadow falloff in the built-in
[Metal](../crates/ev-draw/src/metal/shader.metal) or
[GLSL](../crates/ev-draw/src/linux_egl/quad.frag) fragment shader.
`App::paint` lets you change the geometry and paints. The standard renderers
have no per-widget shader hook. For a custom rendering pipeline, the
integration point is the driver's [`Presenter`](../crates/ev-ui/src/present.rs).

## Repeated fixed-pitch text

For general Unicode or contextual shaping, use the ordinary text path. For terminal cells or rapidly changing ASCII measurements, [`GlyphTable`](../crates/ev-draw/src/text/glyph_table.rs) provides two explicitly different policies:

- `GlyphTable<Cell>` keeps placement local to each pixel-snapped cell. A cluster cannot advance its neighbours. Rebuild stale tables and dependent chunks when their scale or atlas epoch changes.
- `GlyphTable<Quarter>` uses four quarter-pixel variants for independent printable ASCII bytes in a fixed-pitch font; other bytes become `?`. It does not shape ligatures or apply contextual offsets. Prewarm once per scale before painting. When warm, a hit allocates and rasterizes nothing with a reserved output sink. If the atlas rolls, resolve visible glyphs rather than eagerly refilling at the same scale.

For several font sizes, `GlyphTable::quarters_many(&shaper, &atlas, styles)` constructs independent tables while reusing one shaping scratch buffer. When emitting into a retained chunk, call `builder.use_atlas(table.atlas())` **before** glyph lookup so an atlas rollover invalidates the chunk. These are specialised placement and caching policies, not substitutes for a shaped paragraph.

Try enclosing the swatch in a bounded scrolling area. Its shape should remain fixed as only the visible portion changes.

[Next: large lists and surfaces](04-surfaces.md)
