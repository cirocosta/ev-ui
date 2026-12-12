//! Random trees (depth up to 6, up to 300 nodes) from a seeded generator
//! must satisfy the layout invariants and lay out the same way twice.

// test arithmetic on small counts
#![allow(clippy::cast_precision_loss)]

use crate::common;

use std::rc::Rc;

use common::Rig;
use ev_draw::color::Paint;
use ev_draw::text::{FontId, TextStyle};
use ev_ui::{Align, Direction, Edges, Id, Sizing, Style, Ui};

use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_NODES: usize = 300;

/// How many parents had room for all their children, so the containment
/// check ran.
static CHECKED: AtomicUsize = AtomicUsize::new(0);
const MAX_DEPTH: u32 = 6;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    #[allow(clippy::cast_precision_loss)] // small integers
    fn float(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.below(1000) as f32 / 1000.0) * (hi - lo)
    }

    /// An index below `n`.
    #[allow(clippy::cast_possible_truncation)] // n is tiny
    fn pick(&mut self, n: usize) -> usize {
        self.below(n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

struct Gen {
    style: Style,
    /// A label's text and whether it wraps.
    text: Option<(String, bool)>,
    children: Vec<usize>,
}

fn sizing(rng: &mut Rng) -> Sizing {
    match rng.below(5) {
        0 => Sizing::Fixed(rng.float(0.0, 80.0)),
        1 => Sizing::FIT,
        2 => {
            let min = rng.float(0.0, 40.0);
            Sizing::fit(min, min + rng.float(0.0, 100.0))
        }
        3 => {
            let min = rng.float(0.0, 30.0);
            let max = if rng.chance(50) {
                f32::INFINITY
            } else {
                min + rng.float(0.0, 100.0)
            };
            Sizing::Grow {
                weight: rng.float(0.0, 4.0),
                min,
                max,
            }
        }
        _ => Sizing::Percent(rng.float(0.0, 100.0)),
    }
}

fn align(rng: &mut Rng) -> Align {
    [Align::Start, Align::Center, Align::End][rng.pick(3)]
}

fn style(rng: &mut Rng) -> Style {
    Style {
        width: sizing(rng),
        height: sizing(rng),
        direction: if rng.chance(50) {
            Direction::Row
        } else {
            Direction::Column
        },
        padding: Edges {
            left: rng.float(0.0, 8.0),
            top: rng.float(0.0, 8.0),
            right: rng.float(0.0, 8.0),
            bottom: rng.float(0.0, 8.0),
        },
        gap: rng.float(0.0, 6.0),
        align_main: align(rng),
        align_cross: align(rng),
        ..Style::default()
    }
}

fn generate(seed: u64) -> Vec<Gen> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut nodes = vec![Gen {
        style: style(&mut rng),
        text: None,
        children: Vec::new(),
    }];
    let target = 1 + rng.pick(MAX_NODES);
    // breadth first, so the depth limit and the node budget both bite
    let mut queue = std::collections::VecDeque::from([(0usize, 1u32)]);
    while let Some((parent, depth)) = queue.pop_front() {
        if depth >= MAX_DEPTH {
            continue;
        }
        let count = rng.pick(6);
        for _ in 0..count {
            if nodes.len() >= target {
                return nodes;
            }
            let id = nodes.len();
            let words = ["a", "bb", "ccc", "dddd", "eeeee", "ab cd", "long text here"];
            let text = rng
                .chance(30)
                .then(|| (words[rng.pick(7)].repeat(1 + rng.pick(3)), rng.chance(60)));
            nodes.push(Gen {
                style: style(&mut rng),
                text,
                children: Vec::new(),
            });
            nodes[parent].children.push(id);
            if nodes[id].text.is_none() {
                queue.push_back((id, depth + 1));
            }
        }
    }
    nodes
}

fn text_style() -> TextStyle {
    TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: 12.0,
        paint: Paint::indexed(3),
        underline: false,
        strike: false,
        background: None,
    }
}

fn declare(ui: &mut Ui, nodes: &[Gen], i: usize) {
    let id = Id::new("n").with(i as u64);
    let node = &nodes[i];
    match &node.text {
        Some((text, wrap)) => ui.label(id, text, &text_style(), *wrap),
        None => ui.container(id, &node.style, |ui| {
            for &child in &node.children {
                declare(ui, nodes, child);
            }
        }),
    }
}

fn lay_out(nodes: &Rc<Vec<Gen>>, window: (f32, f32), scale: f32) -> Rig {
    let shared = nodes.clone();
    Rig::new(window.0, window.1, scale, move |ui: &mut Ui| {
        declare(ui, &shared, 0);
    })
}

fn rect(rig: &Rig, i: usize) -> [f32; 4] {
    let r = rig
        .rect(Id::new("n").with(i as u64))
        .unwrap_or_else(|| panic!("node {i} has no rectangle"));
    [r.x, r.y, r.w, r.h]
}

/// Checks every invariant for one tree; `tolerance` covers the device
/// pixel rounding of positions.
fn check(nodes: &[Gen], rig: &Rig, tolerance: f32, seed: u64) {
    let rig_scale = 1.0 / (tolerance - 1e-3);
    for (i, node) in nodes.iter().enumerate() {
        let r = rect(rig, i);
        assert!(
            r.iter().all(|v| v.is_finite()),
            "seed {seed}: node {i} {r:?}"
        );
        assert!(r[2] >= 0.0 && r[3] >= 0.0, "seed {seed}: node {i} {r:?}");

        // each sizing rule's own promise, on both axes
        if node.text.is_none() {
            for (axis, sizing) in [(2usize, node.style.width), (3, node.style.height)] {
                let size = r[axis];
                match sizing {
                    Sizing::Fixed(v) => assert!(
                        (size - v).abs() <= tolerance,
                        "seed {seed}: node {i} fixed {v} got {size}"
                    ),
                    Sizing::Fit { min, max } | Sizing::Grow { min, max, .. } => {
                        assert!(
                            size >= min - tolerance,
                            "seed {seed}: node {i} {size} below min {min}"
                        );
                        assert!(
                            size <= max + tolerance,
                            "seed {seed}: node {i} {size} above max {max}"
                        );
                    }
                    Sizing::Percent(_) => {}
                }
            }
        }

        if node.children.is_empty() {
            continue;
        }
        let p = r;
        let pad = node.style.padding;
        let row = node.style.direction == Direction::Row;
        let content = [
            p[0] + pad.left,
            p[1] + pad.top,
            (p[2] - pad.left - pad.right).max(0.0),
            (p[3] - pad.top - pad.bottom).max(0.0),
        ];
        let kids: Vec<[f32; 4]> = node.children.iter().map(|&c| rect(rig, c)).collect();
        // siblings never overlap on the main axis, and without a gap they
        // tile: the same device pixel line ends one and starts the next
        let (start, extent) = if row { (0, 2) } else { (1, 3) };
        let device = |v: f32| (v * rig_scale).round();
        for pair in kids.windows(2) {
            let end = pair[0][start] + pair[0][extent];
            assert!(
                pair[1][start] >= end - tolerance,
                "seed {seed}: siblings of node {i} overlap: {pair:?}"
            );
            if node.style.gap.abs() < f32::EPSILON {
                assert_eq!(
                    device(end),
                    device(pair[1][start]),
                    "seed {seed}: siblings of node {i} do not tile: {pair:?}"
                );
            }
        }
        // when everything fits, everything is inside the content box
        let (main, cross) = if row { (2, 3) } else { (3, 2) };
        let total: f32 =
            kids.iter().map(|k| k[main]).sum::<f32>() + node.style.gap * (kids.len() - 1) as f32;
        let avail = |a: usize| content[a];
        let fits =
            total <= avail(main) + 1e-3 && kids.iter().all(|k| k[cross] <= avail(cross) + 1e-3);
        if fits {
            CHECKED.fetch_add(1, Ordering::Relaxed);
            for (k, &c) in kids.iter().zip(&node.children) {
                assert!(
                    k[0] >= content[0] - tolerance
                        && k[1] >= content[1] - tolerance
                        && k[0] + k[2] <= content[0] + content[2] + tolerance
                        && k[1] + k[3] <= content[1] + content[3] + tolerance,
                    "seed {seed}: child {c} {k:?} outside the content box {content:?} of {i}"
                );
            }
        }
    }
}

#[test]
fn random_trees_satisfy_the_layout_invariants() {
    let mut total_nodes = 0;
    for seed in 1..=150u64 {
        let nodes = Rc::new(generate(seed));
        assert!(nodes.len() <= MAX_NODES);
        total_nodes += nodes.len();
        for scale in [1.0, 2.0, 1.5] {
            let window = (
                50.0 + (seed % 7) as f32 * 120.0,
                40.0 + (seed % 5) as f32 * 150.0,
            );
            let rig = lay_out(&nodes, window, scale);
            check(&nodes, &rig, 1.0 / scale + 1e-3, seed);
        }
    }
    assert!(
        total_nodes > 5000,
        "the generator makes real trees: {total_nodes}"
    );
    let checked = CHECKED.load(Ordering::Relaxed);
    assert!(
        checked > 500,
        "containment was checked for {checked} parents"
    );
}

#[test]
fn layout_is_deterministic_across_two_runs() {
    for seed in [3u64, 17, 99, 123, 4096] {
        let nodes = Rc::new(generate(seed));
        let a = lay_out(&nodes, (640.0, 480.0), 2.0);
        let b = lay_out(&nodes, (640.0, 480.0), 2.0);
        for i in 0..nodes.len() {
            let (ra, rb) = (rect(&a, i), rect(&b, i));
            assert_eq!(
                ra.map(f32::to_bits),
                rb.map(f32::to_bits),
                "seed {seed} node {i}"
            );
        }
    }
}

#[test]
fn relaying_out_the_same_tree_after_a_resize_and_back_is_stable() {
    let nodes = Rc::new(generate(77));
    let mut rig = lay_out(&nodes, (640.0, 480.0), 1.0);
    let before: Vec<_> = (0..nodes.len()).map(|i| rect(&rig, i)).collect();
    rig.send(common::events::resized(200.0, 100.0, 1.0));
    rig.settle();
    rig.send(common::events::resized(640.0, 480.0, 1.0));
    rig.settle();
    let after: Vec<_> = (0..nodes.len()).map(|i| rect(&rig, i)).collect();
    assert_eq!(before, after, "layout keeps no state between frames");
}

fn xywh(rig: &Rig, key: Id) -> [f32; 4] {
    let r = rig
        .rect(key)
        .unwrap_or_else(|| panic!("no rectangle for {key:?}"));
    [r.x, r.y, r.w, r.h]
}

#[test]
fn grow_children_fill_the_space_in_proportion_to_their_weights() {
    for seed in 1..=60u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let count = 1 + rng.pick(6);
        let weights: Vec<f32> = (0..count).map(|_| rng.float(0.5, 4.0)).collect();
        let gap = rng.float(0.0, 8.0);
        let width = rng.float(100.0, 500.0);
        for scale in [1.0f32, 2.0, 1.5] {
            let ws = weights.clone();
            let rig = Rig::new(600.0, 200.0, scale, move |ui: &mut Ui| {
                let parent = Style::row()
                    .size(Sizing::Fixed(width), Sizing::Fixed(20.0))
                    .gap(gap);
                ui.container(Id::new("p"), &parent, |ui| {
                    for (i, &weight) in ws.iter().enumerate() {
                        let kid = Style::row().size(Sizing::grow(weight), Sizing::Fixed(10.0));
                        ui.container(Id::new("k").with(i as u64), &kid, |_| {});
                    }
                });
            });
            let tol = 1.0 / scale + 1e-3;
            let kids: Vec<[f32; 4]> = (0..count)
                .map(|i| xywh(&rig, Id::new("k").with(i as u64)))
                .collect();
            let total_w: f32 = weights.iter().sum();
            let free = width - gap * (count - 1) as f32;
            let last = kids[count - 1];
            assert!(
                (last[0] + last[2] - width).abs() <= tol,
                "seed {seed} scale {scale}: the children end at {} of {width}",
                last[0] + last[2]
            );
            for (k, w) in kids.iter().zip(&weights) {
                assert!(
                    (k[2] - free * w / total_w).abs() <= tol * 2.0,
                    "seed {seed} scale {scale}: share {} of {}",
                    k[2],
                    free * w / total_w
                );
            }
        }
    }
}

#[test]
fn a_fit_parent_of_grow_children_is_as_wide_as_the_widest_content() {
    for seed in 1..=40u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let lengths: Vec<usize> = (0..=rng.pick(5)).map(|_| 1 + rng.pick(20)).collect();
        let pad = rng.float(0.0, 10.0);
        let ls = lengths.clone();
        let rig = Rig::new(600.0, 400.0, 1.0, move |ui: &mut Ui| {
            ui.floating(
                Id::new("f"),
                ev_ui::Anchor::Point(ev_draw::geom::Point::new(0.0, 0.0)),
                &Style::column().pad(pad),
                |ui| {
                    for (i, &len) in ls.iter().enumerate() {
                        let item = Style::row().size(Sizing::GROW, Sizing::FIT);
                        ui.container(Id::new("i").with(i as u64), &item, |ui| {
                            ui.label(Id::new("t"), &"m".repeat(len), &text_style(), false);
                        });
                    }
                },
            );
        });
        // the fixed shaper: 6 per character at size 10
        let widest = 6.0 * *lengths.iter().max().unwrap_or(&0) as f32;
        let float = xywh(&rig, Id::new("f"));
        assert!(
            (float[2] - (widest + 2.0 * pad)).abs() <= 1.0,
            "seed {seed}: float {} for content {widest} and padding {pad}",
            float[2]
        );
        for i in 0..lengths.len() {
            let item = xywh(&rig, Id::new("i").with(i as u64));
            assert!(
                (item[2] - widest).abs() <= 1.0,
                "seed {seed}: item {}",
                item[2]
            );
        }
    }
}

#[test]
fn scroll_offsets_follow_random_wheels_and_stay_clamped() {
    for seed in 1..=20u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let heights: Vec<f32> = (0..2 + rng.pick(10))
            .map(|_| rng.float(5.0, 60.0))
            .collect();
        let content: f32 = heights.iter().sum();
        let view = 80.0f32;
        let hs = heights.clone();
        let mut rig = Rig::new(300.0, 200.0, 2.0, move |ui: &mut Ui| {
            let style = Style::column().size(Sizing::Fixed(100.0), Sizing::Fixed(view));
            ui.scroll(Id::new("s"), &style, |ui| {
                for (i, &h) in hs.iter().enumerate() {
                    let row = Style::row().size(Sizing::Fixed(100.0), Sizing::Fixed(h));
                    ui.container(Id::new("r").with(i as u64), &row, |_| {});
                }
            });
        });
        let mut offset = 0.0f64;
        for _ in 0..25 {
            let dy = rng.float(-120.0, 120.0);
            rig.send(common::events::scroll(10.0, 10.0, 0.0, dy));
            rig.settle();
            offset = (offset - f64::from(dy)).clamp(0.0, f64::from((content - view).max(0.0)));
            let first = xywh(&rig, Id::within(Id::new("s"), Id::new("r").with(0)));
            assert_eq!(
                f64::from(first[1]),
                -(offset * 2.0).round() / 2.0,
                "seed {seed}"
            );
        }
    }
}

#[test]
fn nested_scroll_containers_scroll_the_one_under_the_pointer() {
    let mut rig = Rig::new(300.0, 300.0, 1.0, |ui: &mut Ui| {
        let outer = Style::column().size(Sizing::Fixed(200.0), Sizing::Fixed(150.0));
        ui.scroll(Id::new("outer"), &outer, |ui| {
            let inner = Style::column().size(Sizing::Fixed(150.0), Sizing::Fixed(60.0));
            ui.scroll(Id::new("inner"), &inner, |ui| {
                for i in 0..6u64 {
                    let row = Style::row().size(Sizing::Fixed(150.0), Sizing::Fixed(30.0));
                    ui.container(Id::new("r").with(i), &row, |_| {});
                }
            });
            ui.spacer(Sizing::Fixed(10.0), Sizing::Fixed(300.0));
        });
    });
    let outer = Id::new("outer");
    let inner = Id::within(outer, Id::new("inner"));
    let row = |i: u64| Id::within(inner, Id::new("r").with(i));
    // over the inner container the wheel moves it, not the outer one
    rig.send(common::events::scroll(10.0, 10.0, 0.0, -40.0));
    rig.settle();
    assert!((xywh(&rig, row(0))[1] + 40.0).abs() < 1e-3);
    assert!(xywh(&rig, inner)[1].abs() < 1e-3, "the outer one stayed");
    // at the inner limit (content 180, view 60: 120 at most) it does not chain
    rig.send(common::events::scroll(10.0, 10.0, 0.0, -500.0));
    rig.settle();
    assert!((xywh(&rig, row(0))[1] + 120.0).abs() < 1e-3);
    assert!(xywh(&rig, inner)[1].abs() < 1e-3);
    // even a full pixel of tiny deltas stays with the clamped inner scroller.
    let tick = |sign: f32| common::events::scroll(10.0, 10.0, 0.0, sign / 1024.0);
    for _ in 0..1024 {
        rig.send(tick(-1.0));
    }
    assert!(!rig.frame());
    // 119.5 still rounds to 120. the next tick changes the visible pixel.
    for _ in 0..512 {
        rig.send(tick(1.0));
    }
    assert!(!rig.frame());
    rig.send(tick(1.0));
    assert!(rig.frame());
    assert_eq!(xywh(&rig, row(0))[1], -119.0);
    rig.send(tick(-1.0));
    assert!(rig.frame());
    assert_eq!(xywh(&rig, row(0))[1], -120.0);
    assert_eq!(xywh(&rig, inner)[1], 0.0);
    // below the inner one, over the outer one's own content, the outer moves
    rig.send(common::events::scroll(10.0, 100.0, 0.0, -50.0));
    rig.settle();
    assert!((xywh(&rig, inner)[1] + 50.0).abs() < 1e-3);
}

#[test]
fn nested_clips_never_draw_with_an_empty_clip() {
    for seed in 1..=30u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let sizes: Vec<(f32, f32)> = (0..4)
            .map(|_| (rng.float(0.0, 120.0), rng.float(0.0, 120.0)))
            .collect();
        let rig = Rig::new(200.0, 200.0, 2.0, move |ui: &mut Ui| {
            fn nest(ui: &mut Ui, sizes: &[(f32, f32)], depth: usize) {
                let Some(&(w, h)) = sizes.first() else {
                    return;
                };
                let style = Style::row()
                    .size(Sizing::Fixed(w), Sizing::Fixed(h))
                    .clip()
                    .fill(Paint::indexed(1));
                ui.container(Id::new("c").with(depth as u64), &style, |ui| {
                    ui.spacer(Sizing::Fixed(-20.0), Sizing::Fixed(0.0));
                    let child = Style::row()
                        .size(Sizing::Fixed(150.0), Sizing::Fixed(150.0))
                        .fill(Paint::indexed(2));
                    ui.container(Id::new("leaf").with(depth as u64), &child, |_| {});
                    nest(ui, &sizes[1..], depth + 1);
                });
            }
            nest(ui, &sizes, 0);
        });
        for (instance, slot) in rig.driver().presenter().0.resolved() {
            let [_, _, w, h] = slot.clip;
            assert!(
                w > 0.0 && h > 0.0,
                "seed {seed}: {instance:?} drawn with clip {:?}",
                slot.clip
            );
        }
    }
}
