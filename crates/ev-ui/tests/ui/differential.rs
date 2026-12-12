//! Retained versus rebuilt: the same random application is driven through
//! two rigs with the same events. One keeps every cache (shaped text,
//! chunks, reused layouts and hashes, copied `cached` subtrees); the other
//! has every cache cleared before each frame. compare every node and
//! every instance after 300 mutations on a fully warm atlas. from cold,
//! a rebuild may retain extra glyphs beyond the clip once another label
//! warmed them. exclude only bitmap quads entirely outside that clip.

// the model's numbers are small and exact
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]

use crate::common;

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use common::Rig;
use common::events::{key_down, key_up, pointer_down, pointer_move, pointer_up, resized, scroll};
use ev_draw::atlas::{Atlas, GlyphKey};
use ev_draw::color::Paint;
use ev_draw::frame::Slot;
use ev_draw::geom::{Point, Rect};
use ev_draw::text::{FixedShaper, FontId, Shaper, TextStyle};
use ev_host::{Event, Key};
use ev_ui::{Align, Anchor, Id, Role, Sizing, Style, Ui};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn float(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.below(1000) as f32 / 1000.0) * (hi - lo)
    }
}

#[derive(Clone, Hash)]
struct Item {
    text: String,
    color: u8,
    /// Bits: underline, strike, background.
    deco: u8,
    height: u32,
    wrap: bool,
}

#[derive(Clone)]
struct Panel {
    visible: bool,
    cached: bool,
    width: u32,
    items: Vec<Item>,
}

impl Panel {
    /// Everything the panel's closure reads: its key.
    fn key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.width.hash(&mut h);
        self.items.hash(&mut h);
        h.finish()
    }
}

struct Model {
    panels: Vec<Panel>,
    menu: Option<(f32, f32)>,
    /// A button that floats over the panels, clipped to them.
    jump: bool,
    status: String,
}

const WORDS: [&str; 6] = [
    "alpha",
    "beta gamma",
    "d",
    "a longer line of text",
    "x y z",
    "q",
];

fn text(color: u8, deco: u8) -> TextStyle {
    TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(color),
        underline: deco & 1 != 0,
        strike: deco & 2 != 0,
        background: (deco & 4 != 0).then(|| Paint::indexed(6)),
    }
}

fn body(ui: &mut Ui, index: usize, panel: &Panel) {
    let style = Style::column()
        .size(Sizing::Fixed(panel.width as f32), Sizing::GROW)
        .fill(Paint::indexed(1))
        .pad(4.0)
        .gap(2.0);
    ui.container(Id::new("panel").with(index as u64), &style, |ui| {
        ui.scroll(
            Id::new("list"),
            &Style::column().size(Sizing::GROW, Sizing::GROW).gap(1.0),
            |ui| {
                for (i, item) in panel.items.iter().enumerate() {
                    let row = Style::row()
                        .size(Sizing::GROW, Sizing::fit(item.height as f32, 1000.0))
                        .fill(Paint::indexed(item.color % 8))
                        .radius(2.0)
                        .gap(3.0)
                        .align(Align::Start, Align::Center);
                    ui.clickable(
                        Id::new("item").with(i as u64),
                        Role::ListItem,
                        &item.text,
                        &row,
                        |ui, r| {
                            // an application highlight that follows hover
                            let dot = Style::row()
                                .size(Sizing::Fixed(6.0), Sizing::Fixed(6.0))
                                .fill(Paint::indexed(if r.hovered { 5 } else { 6 }));
                            ui.container(Id::new("dot"), &dot, |_| {});
                            ui.label(
                                Id::new("t"),
                                &item.text,
                                &text(3 + item.color % 3, item.deco),
                                item.wrap,
                            );
                        },
                    );
                }
            },
        );
    });
}

fn build(ui: &mut Ui, model: &Model, use_cache: bool) {
    ui.container(Id::new("row"), &Style::row().grow(), |ui| {
        for (i, panel) in model.panels.iter().enumerate().filter(|(_, p)| p.visible) {
            if use_cache && panel.cached {
                let cid = Id::new("cache").with(i as u64);
                // the owner rebuilds a subtree the user touched: the
                // highlight follows which item is hovered
                let touched = ui.interacted_within(cid);
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (touched, touched.then(|| ui.hovered())).hash(&mut h);
                let key = panel.key() ^ h.finish();
                ui.cached(cid, key, |ui| body(ui, i, panel));
            } else {
                body(ui, i, panel);
            }
        }
    });
    let status = Style::row()
        .size(Sizing::GROW, Sizing::Fixed(16.0))
        .layer()
        .fill(Paint::indexed(2));
    ui.container(Id::new("status"), &status, |ui| {
        ui.label(Id::new("s"), &model.status, &text(4, 0), false);
    });
    if model.jump {
        let corner = Anchor::Inside {
            id: Id::new("row"),
            x: Align::End,
            y: Align::End,
            offset: Point::new(-8.0, -8.0),
        };
        ui.floating_clipped(
            Id::new("jump"),
            corner,
            Id::new("row"),
            &Style::column().fill(Paint::indexed(2)).pad(3.0),
            |ui| {
                let style = Style::row().size(Sizing::Fixed(90.0), Sizing::Fixed(24.0));
                ui.clickable(Id::new("go"), Role::Button, "go", &style, |ui, _| {
                    ui.label(Id::new("l"), "latest", &text(3, 0), false);
                });
            },
        );
    }
    if let Some((x, y)) = model.menu {
        ui.floating(
            Id::new("menu"),
            Anchor::Point(Point::new(x, y)),
            &Style::column().fill(Paint::indexed(2)).pad(3.0),
            |ui| {
                for i in 0..3u64 {
                    let row = Style::row().size(Sizing::GROW, Sizing::Fixed(14.0));
                    ui.clickable(Id::new("m").with(i), Role::MenuItem, "m", &row, |ui, _| {
                        ui.label(Id::new("l"), "menu item", &text(3, 0), false);
                    });
                }
            },
        );
    }
}

const SCALE: f32 = 2.0;

fn rig(model: &Rc<RefCell<Model>>, warm: bool) -> Rig {
    let model = model.clone();
    let atlas = Atlas::default();
    if warm {
        // all labels in this fixture use printable ASCII at 10pt.
        for glyph in b' '..=b'~' {
            for subpixel in 0..4 {
                let key = GlyphKey {
                    font: FontId(0),
                    glyph: u32::from(glyph),
                    size_q: 80,
                    subpixel,
                };
                atlas.glyph(key, &mut |bitmap| FixedShaper.rasterize(key, bitmap));
            }
        }
    }
    Rig::with_atlas(500.0, 300.0, SCALE, atlas, move |ui: &mut Ui| {
        build(ui, &model.borrow(), true);
    })
}

type Pixels = Vec<([f32; 4], [f32; 2], [f32; 4], u32, Paint)>;

// match the text vertex path in shader.metal. the emitted bitmap rect
// already has its bearings. the slot shift and bitmap snap separately.
fn clipped_bitmap(rect: Rect, slot: &Slot) -> bool {
    let [x, y, w, h] = slot.clip;
    if w <= 0.0 || h <= 0.0 {
        return false;
    }
    let snap = |v: f32| (v * SCALE + 0.5).floor();
    let ink = Rect::new(
        snap(rect.x) + snap(slot.offset[0]),
        snap(rect.y) + snap(slot.offset[1]),
        snap(rect.w),
        snap(rect.h),
    );
    let clip = Rect::new(x * SCALE, y * SCALE, w * SCALE, h * SCALE);
    ink.intersect(clip).is_empty()
}

fn pixels(rig: &Rig, warm: bool) -> (Pixels, Vec<String>) {
    let drawn = rig
        .driver()
        .presenter()
        .0
        .resolved()
        .filter(|(i, s)| warm || i.glyph_slot().is_none() || !clipped_bitmap(i.rect(), s))
        .map(|(i, s)| {
            let r = i.rect();
            (
                [r.x, r.y, r.w, r.h],
                s.offset,
                s.clip,
                i.glyph_slot().map_or(u32::MAX, |g| g.0),
                i.fill_paint(),
            )
        })
        .collect();
    let nodes = rig
        .driver()
        .geometry()
        .iter()
        .map(|n| format!("{:?} {:?}", n.id(), n.rect()))
        .collect();
    (drawn, nodes)
}

fn mutate(rng: &mut Rng, model: &mut Model, events: &mut Vec<Event>) -> usize {
    let panels = model.panels.len();
    let p = rng.below(panels);
    let kind = rng.below(18);
    match kind {
        0 => {
            let panel = &mut model.panels[p];
            if !panel.items.is_empty() {
                let i = rng.below(panel.items.len());
                panel.items[i].text = WORDS[rng.below(WORDS.len())].repeat(1 + rng.below(3));
            }
        }
        1 => {
            let panel = &mut model.panels[p];
            if !panel.items.is_empty() {
                let i = rng.below(panel.items.len());
                panel.items[i].color = u8::try_from(rng.below(8)).unwrap_or(0);
            }
        }
        2 => {
            let panel = &mut model.panels[p];
            if !panel.items.is_empty() {
                let i = rng.below(panel.items.len());
                panel.items[i].height = 8 + u32::try_from(rng.below(30)).unwrap_or(0);
            }
        }
        3 => {
            let at = rng.below(model.panels[p].items.len() + 1);
            let item = Item {
                text: WORDS[rng.below(WORDS.len())].to_string(),
                color: u8::try_from(rng.below(8)).unwrap_or(0),
                deco: 0,
                height: 10 + u32::try_from(rng.below(20)).unwrap_or(0),
                wrap: rng.below(2) == 0,
            };
            model.panels[p].items.insert(at, item);
        }
        4 => {
            let panel = &mut model.panels[p];
            if panel.items.len() > 1 {
                let i = rng.below(panel.items.len());
                panel.items.remove(i);
            }
        }
        5 => model.panels[p].visible ^= true,
        6 => {
            model.menu = if rng.below(3) == 0 {
                None
            } else {
                Some((rng.float(0.0, 480.0), rng.float(0.0, 280.0)))
            };
        }
        7 => events.push(pointer_move(rng.float(0.0, 500.0), rng.float(0.0, 300.0))),
        8 => events.push(scroll(
            rng.float(0.0, 500.0),
            rng.float(0.0, 300.0),
            0.0,
            rng.float(-80.0, 80.0),
        )),
        9 => {
            let w = [500.0, 420.0, 560.0][rng.below(3)];
            events.push(resized(w, 300.0, SCALE));
        }
        10 => model.status = WORDS[rng.below(WORDS.len())].to_string(),
        11 => {
            let (x, y) = (rng.float(0.0, 500.0), rng.float(0.0, 300.0));
            events.push(pointer_down(x, y));
            events.push(pointer_up(x, y));
        }
        12 => events.push(Event::Visibility(true)),
        13 => model.panels[p].cached ^= true,
        14 => model.panels[p].width = 60 + u32::try_from(rng.below(120)).unwrap_or(0),
        15 => {
            // a focus ring somewhere, possibly under the menu or the button
            events.push(key_down(Key::Tab));
            events.push(key_up(Key::Tab));
        }
        16 => model.jump ^= true,
        _ => {
            // toggle one decoration of a label: its text, font and color stay
            let panel = &mut model.panels[p];
            if !panel.items.is_empty() {
                let i = rng.below(panel.items.len());
                panel.items[i].deco ^= 1 << rng.below(3);
            }
        }
    }
    kind
}

fn run(seed: u64, warm: bool) -> u32 {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let panels = (0..4)
        .map(|_| Panel {
            visible: true,
            cached: rng.below(4) != 0,
            width: 60 + u32::try_from(rng.below(100)).unwrap_or(0),
            items: (0..6)
                .map(|i| Item {
                    text: WORDS[i % WORDS.len()].to_string(),
                    color: u8::try_from(i).unwrap_or(0),
                    deco: 0,
                    height: 14,
                    wrap: i % 2 == 0,
                })
                .collect(),
        })
        .collect();
    let model = Rc::new(RefCell::new(Model {
        panels,
        menu: None,
        jump: false,
        status: "ready".into(),
    }));
    let mut retained = rig(&model, warm);
    let mut rebuilt = rig(&model, warm);
    let mut copied = 0;
    let mut last;
    for step in 0..300 {
        let mut events = Vec::new();
        let kind = mutate(&mut rng, &mut model.borrow_mut(), &mut events);
        // a change of the model needs a frame whatever else happens
        events.push(Event::Visibility(true));
        last = format!("{events:?}");
        for e in events {
            retained.send(e.clone());
            rebuilt.send(e);
        }
        let n = retained.settle();
        // the reference starts every frame from nothing
        let mut m = 0;
        loop {
            rebuilt.driver_mut().clear_caches();
            if !rebuilt.frame() {
                break;
            }
            m += 1;
        }
        let _ = (n, m);
        copied += retained.stats().nodes_cached;
        let (a, b) = (pixels(&retained, warm), pixels(&rebuilt, warm));
        let off = a.1.iter().zip(&b.1).position(|(x, y)| x != y);
        assert!(
            a.1 == b.1,
            "seed {seed} step {step} (mutation {kind}): geometry differs: {} vs {} nodes, first at {off:?}: {:?} vs {:?}",
            a.1.len(),
            b.1.len(),
            off.map(|i| &a.1[i]),
            off.map(|i| &b.1[i]),
        );
        let first = a.0.iter().zip(&b.0).position(|(x, y)| x != y);
        assert!(
            a.0 == b.0,
            "seed {seed} step {step} (mutation {kind}): pixels differ ({} vs {} instances), \
             first at {first:?}: {:?} vs {:?}; cached {} frames {} {} events {}",
            a.0.len(),
            b.0.len(),
            first.map(|i| &a.0[i]),
            first.map(|i| &b.0[i]),
            retained.stats().nodes_cached,
            retained.stats().frames,
            rebuilt.stats().frames,
            last,
        );
    }
    copied
}

#[test]
fn the_retained_path_draws_what_a_rebuild_draws() {
    let mut copied = 0;
    for seed in 1..=12 {
        copied += run(seed, true);
    }
    assert!(copied > 500, "the cached path was exercised: {copied}");
}

#[test]
fn cold_paint_preserves_every_visible_instance_on_rebuild() {
    for seed in 1..=12 {
        run(seed, false);
    }
}

#[test]
fn copied_rows_match_rebuilds_after_reordering_removal_and_resizing() {
    use std::cell::Cell;

    const ROWS: u8 = 64;
    let order = Rc::new(Cell::new((false, false, false)));
    let make = || {
        let order = order.clone();
        Rig::new(320.0, 800.0, 1.0, move |ui: &mut Ui| {
            let (reverse, changed, removed) = order.get();
            for at in 0..ROWS {
                let i = if reverse { ROWS - 1 - at } else { at };
                if removed && i == 17 {
                    continue;
                }
                let scroll = Id::new("scroll").with(u64::from(i));
                ui.set_scroll_offset(scroll, f32::from(i % 8));
                let key = u8::from(changed && i == 21);
                ui.cached(Id::new("row").with(u64::from(i)), u64::from(key), |ui| {
                    let viewport = Style::column().size(Sizing::Fixed(60.0), Sizing::Fixed(12.0));
                    ui.scroll(scroll, &viewport, |ui| {
                        let content = Style::column()
                            .size(Sizing::GROW, Sizing::Fixed(24.0))
                            .fill(Paint::indexed(i % 5 + key));
                        ui.container(Id::new("content"), &content, |_| {});
                    });
                    ui.floating(
                        Id::new("badge").with(u64::from(i)),
                        Anchor::below(scroll),
                        &Style::row()
                            .size(Sizing::Fixed(4.0), Sizing::Fixed(4.0))
                            .fill(Paint::indexed(i % 7)),
                        |_| {},
                    );
                });
            }
        })
    };
    let (mut retained, mut rebuilt) = (make(), make());
    let redraw = Event::Visibility(true);
    for (model, event, copied) in [
        ((true, false, false), redraw.clone(), ROWS),
        ((true, true, false), redraw.clone(), ROWS - 1),
        ((false, true, true), redraw.clone(), ROWS - 1),
        ((false, true, true), resized(300.0, 800.0, 1.0), 0),
        ((false, true, true), resized(300.0, 800.0, 2.0), 0),
        ((true, true, false), redraw, ROWS - 1),
    ] {
        order.set(model);
        rebuilt.driver_mut().clear_caches();
        retained.send(event.clone());
        rebuilt.send(event);
        assert!(retained.frame() && rebuilt.frame());
        assert_eq!(retained.stats().nodes_cached, 3 * u32::from(copied));
        assert_eq!(rebuilt.stats().nodes_cached, 0);
        assert_eq!(
            pixels(&retained, true),
            pixels(&rebuilt, true),
            "model {model:?}"
        );
    }
}
