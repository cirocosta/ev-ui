#[path = "merged/crates/ev-draw/tests/support/mod.rs"]
mod support;
use ev_draw::{
    chunk::{Chunk, ChunkBuilder},
    color::{Paint, Palette, Rgba},
    frame::Slot,
    geom::{Point, Rect, Scale, Size},
    instance::Instance,
    metal::{Present, Target},
    text::{CoreTextShaper, Lines, Shaper, StyleRun, TextStyle, shape},
};
use std::io::Write;
use std::sync::Arc;
use std::time::Instant;
use support::{Env, env_with_page_limit};

const HEIGHT: usize = 366;
const WIDTH: usize = 680;
const FRAMES: usize = 62;
const NAMES: &[(&str, &str)] = &[
    ("Stockholm", "Gamla stan"),
    ("Tokyo", "東京"),
    ("Prague", "Praha"),
    ("Copenhagen", "København"),
    ("Taipei", "臺北"),
    ("Athens", "Αθήνα"),
    ("Málaga", "Andalucía"),
    ("Helsinki", "Helsingfors"),
    ("Seoul", "서울"),
    ("Montreal", "Montréal"),
    ("Lisbon", "Lisboa"),
    ("Reykjavik", "Reykjavík"),
    ("Kyoto", "京都"),
    ("Munich", "München"),
];
fn text(
    b: &mut ChunkBuilder,
    env: &Env,
    shaper: &CoreTextShaper,
    s: &str,
    x: f32,
    y: f32,
    size: f32,
    weight: u16,
    color: u8,
) {
    let style = TextStyle {
        font: shaper.font("system-ui", weight, false),
        size,
        line_height: size * 1.25,
        paint: Paint::indexed(color),
        underline: false,
        strike: false,
        background: None,
    };
    let shaped = Arc::new(shape(
        shaper,
        s,
        &[StyleRun {
            len: s.len() as u32,
            style,
        }],
    ));
    let mut lines = Lines::default();
    shaped.wrap(None, &mut lines);
    b.text(
        Point::new(x, y),
        &shaped,
        &Arc::new(lines),
        shaper,
        &env.atlas,
        Scale(1.0),
    );
}
struct Scene {
    env: Env,
    title: Chunk,
    held: Chunk,
    rows: Vec<Chunk>,
}
impl Scene {
    fn new(held: usize, shaper: &CoreTextShaper) -> Self {
        let mut env = env_with_page_limit(1 << 15, 2048, 16).unwrap();
        env.renderer.set_atlas_quota(0);
        let red = [220, 0, 0, 255].repeat(128 * 128);
        for _ in 0..held {
            env.atlas.image(128, 128, &red);
        }
        let mut b = ChunkBuilder::new();
        text(&mut b, &env, shaper, "Atlas stress", 21., 13., 22., 700, 1);
        text(
            &mut b,
            &env,
            shaper,
            "CoreText   /   offscreen Metal",
            22.,
            43.,
            13.,
            500,
            2,
        );
        let title = b.finish(Size::new(270., 70.), &env.arena);
        b.back(Instance::quad(Rect::new(0., 0., 218., 32.), Paint::indexed(5)).radius(8.));
        b.back(Instance::quad(Rect::new(12., 12., 8., 8.), Paint::indexed(3)).radius(4.));
        text(
            &mut b,
            &env,
            shaper,
            "16 MiB queued   /   quota 0",
            29.,
            7.,
            14.,
            600,
            3,
        );
        let held = b.finish(Size::new(218., 32.), &env.arena);
        let mut scene = Self {
            env,
            title,
            held,
            rows: Vec::new(),
        };
        scene.style(shaper, false);
        scene
    }
    fn style(&mut self, shaper: &CoreTextShaper, bold: bool) {
        let mut b = ChunkBuilder::new();
        self.rows = NAMES
            .iter()
            .enumerate()
            .map(|(i, (name, local))| {
                b.back(Instance::quad(Rect::new(0., 8., 31., 30.), Paint::indexed(5)).radius(7.));
                text(
                    &mut b,
                    &self.env,
                    shaper,
                    &format!("{:02}", i + 1),
                    7.,
                    14.,
                    14.,
                    600,
                    3,
                );
                text(
                    &mut b,
                    &self.env,
                    shaper,
                    name,
                    48.,
                    if bold { 9. } else { 11. },
                    if bold { 21. } else { 18. },
                    if bold { 700 } else { 500 },
                    1,
                );
                text(&mut b, &self.env, shaper, local, 245., 12., 17., 500, 2);
                b.back(Instance::quad(
                    Rect::new(0., 45., 640., 1.),
                    Paint::indexed(4),
                ));
                b.finish(Size::new(640., 46.), &self.env.arena)
            })
            .collect();
    }
    fn render(&mut self, w: usize, scroll: i32, palette: &Palette) -> (Vec<u8>, [u128; 8]) {
        let env = &mut self.env;
        let mut target = env.target(w, HEIGHT);
        let start = Instant::now();
        let width = w as f32;
        env.begin(width, HEIGHT as f32, 1., palette.colors[0]);
        let slot = env.slot(0., 0.);
        env.frame.draw(&self.title, slot);
        let held = env.slot(width - 240., 20.);
        env.frame.draw(&self.held, held);
        env.frame.mid(
            Instance::quad(Rect::new(0., 73., width, 1.), Paint::indexed(4)),
            slot,
        );
        env.frame.mid(
            Instance::quad(
                Rect::new(width - 10., 82. + scroll as f32 * 0.39, 4., 117.),
                Paint::indexed(3),
            )
            .radius(2.),
            slot,
        );
        let clip = Rect::new(22., 78., width - 44., 278.);
        for (i, row) in self.rows.iter().enumerate() {
            let y = (i * 46) as i32 - scroll;
            if y + 46 > 0 && y < 278 {
                let row_slot = env
                    .frame
                    .slot(Slot::new(Point::new(22., 78. + y as f32), clip, 1.));
                env.frame.draw(row, row_slot);
            }
        }
        let begin = Instant::now();
        let (stats, timing) = env.renderer.render_measured(
            &env.frame,
            palette,
            Target::Offscreen(&mut target),
            Present::Now,
        );
        let end = Instant::now();
        if let Some(e) = env.renderer.take_error() {
            panic!("{e}");
        }
        assert!(!stats.skipped && stats.atlas_bytes <= 256 * 1024);
        env.frames += 1;
        assert_eq!(env.renderer.submitted_serial(), env.frames);
        let raw = target.read().unwrap();
        let read_end = Instant::now();
        env.wait();
        let cost = env.renderer.last_atlas_cost();
        let a = timing.atlas.unwrap();
        let gpu = env.renderer.last_gpu_time().unwrap();
        (
            raw,
            [
                (begin - start).as_nanos(),
                (end - begin).as_nanos(),
                (a.end - a.begin).as_nanos(),
                cost.apply_time.as_nanos(),
                gpu.as_nanos(),
                (read_end - end).as_nanos(),
                cost.uploaded_bytes as u128,
                cost.prefix_bytes as u128,
            ],
        )
    }
}
fn main() {
    let shaper = CoreTextShaper::new();
    let mut held = Scene::new(256, &shaper);
    let mut control = Scene::new(0, &shaper);
    let mut csv = std::fs::File::create("../atlas-timing.csv").unwrap();
    writeln!(csv,"frame,width,scroll,style,theme,assemble_ns,render_cpu_ns,atlas_cpu_ns,apply_cpu_ns,gpu_ns,sync_readback_ns,uploaded_bytes,prefix_bytes").unwrap();
    for i in 0..FRAMES {
        let ease = |start: usize, span: usize| {
            let u = ((i.saturating_sub(start) as f32) / span as f32).clamp(0., 1.);
            u * u * (3. - 2. * u)
        };
        let scroll = (348. * (ease(4, 23) - ease(33, 24))).round() as i32;
        let w = WIDTH - (158. * (ease(14, 13) - ease(35, 14))).round() as usize;
        let bold = (26..56).contains(&i);
        let light = (31..51).contains(&i);
        if i == 26 || i == 56 {
            held.style(&shaper, bold);
            control.style(&shaper, bold);
        }
        let mut p = Palette::default();
        let colors = if light {
            [
                0xfaf9f5ff, 0x14233aff, 0x54647aff, 0x176e5aff, 0xe2e5e4ff, 0xe0f2ebff,
            ]
        } else {
            [
                0x121a29ff, 0xf1f4faff, 0xb1bed6ff, 0x7fe7c3ff, 0x27334aff, 0x193d40ff,
            ]
        };
        for (n, hex) in colors.iter().enumerate() {
            p.colors[n] = Rgba::hex(*hex);
        }
        let (raw, m) = held.render(w, scroll, &p);
        let (reference, _) = control.render(w, scroll, &p);
        assert_eq!(raw.len(), reference.len());
        assert_eq!(
            raw.iter().zip(&reference).filter(|(a, b)| a != b).count(),
            0,
            "pixels differed on frame {i}"
        );
        assert_eq!(held.env.atlas.epoch(), 0);
        assert_eq!(held.env.renderer.atlas_quota(), 0);
        if i == 0 {
            assert!(m[7] >= 16 * 1024 * 1024);
        }
        if (1..=4).contains(&i) || (27..=33).contains(&i) || i >= 57 {
            assert_eq!(m[6], 0);
        }
        let mut full = [0x24u8, 0x15, 0x0d, 255].repeat(WIDTH * HEIGHT);
        for (dst, src) in full
            .chunks_exact_mut(WIDTH * 4)
            .zip(raw.chunks_exact(w * 4))
        {
            let x = (WIDTH - w) / 2 * 4;
            dst[x..x + w * 4].copy_from_slice(src);
        }
        std::fs::write(format!("../atlas-frames/frame-{i:03}.bgra"), &full).unwrap();
        let style = if bold { "bold" } else { "regular" };
        let theme = if light { "light" } else { "dark" };
        writeln!(
            csv,
            "{i},{w},{scroll},{style},{theme},{},{},{},{},{},{},{},{}",
            m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7]
        )
        .unwrap();
    }
    let mut out = Vec::new();
    held.env.atlas.take_batches(
        ev_draw::atlas::BatchLimits {
            needed: u32::MAX,
            quota: 0,
        },
        &mut out,
    );
    assert_eq!(out.len(), 256);
    eprintln!(
        "all {FRAMES} Metal frames matched the control pixel for pixel, 256 earlier 128x128 images untouched"
    );
}
