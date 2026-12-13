# 3. Paint your own content

Use widgets for the controls around a chart, editor, or canvas. For the
custom body, reserve space in `build` and fill it in `paint`. Layout owns
the rectangle; drawing owns the pixels.

```mermaid
flowchart LR
    A["build: reserve a node"] --> B["Save its scoped ID"]
    B --> C["paint: get rect and visible_rect"]
    C --> D["Place in rect, clip to visible_rect"]
```

Run this in the macOS crate from the [first window], replacing `src/main.rs`.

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

Use the ID returned from `reserve`, not the unscoped name. Use the whole
layout rectangle for placement, even when only a corner is visible. If
`visible_rect` returns `None`, skip drawing. A zero-size slot clip means
**no clipping**, not an empty intersection.

The swatch submits one transient quad. For a chart whose geometry rarely
changes, retain a [draw chunk] and change the slot's position or clip as
the viewport moves. Use indexed paints for theme colors so changing the
palette doesn't require rebuilding retained geometry. Draw custom content
inside a floating layer with `App::paint_float`, not the main paint hook
underneath it.

Try wrapping the swatch in a bounded scrolling region and hiding part of
it. Scrolling should reveal the same rectangle through the clip, not scale
it to whatever area is visible.

[first window]: 01-first-window.md
[draw chunk]: ../crates/ev-draw/src/frame.rs

[Next: make a large list](04-surfaces.md) · [Home](../README.md)
