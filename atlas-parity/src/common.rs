use ev_draw::{
    arena::Arena,
    atlas::Atlas,
    chunk::{Chunk, ChunkBuilder},
    color::Rgba,
    frame::{Frame, Slot},
    geom::{Point, Rect, Size},
    instance::Instance,
};
use std::{
    process::Command,
    time::{Duration, Instant},
};

struct Scene {
    atlas: Atlas,
    first: Chunk,
    forward: Chunk,
    reversed: Chunk,
}

impl Scene {
    fn new(atlas: &Atlas, arena: &Arena) -> Self {
        let size = Size::new(512., 384.);
        let glyphs: Vec<_> = (0..8u8)
            .map(|i| atlas.image(256, 256, &[32 + i, 0, 0, 255].repeat(256 * 256)))
            .collect();
        let blue = atlas.image(16, 16, &[0, 0, 255, 255].repeat(16 * 16));
        assert_eq!(blue.0, 8);
        let glyph = |x, w, g| {
            Instance::image_glyph(Rect::new(x, 184., w, 16.), g, Rgba::hex(0xffff_ffff).into())
                .color_bitmap()
        };
        let stripes = |reverse| {
            let mut b = ChunkBuilder::new();
            for (i, &g) in (0u8..).zip(&glyphs) {
                let x = if reverse { 7 - i } else { i };
                b.fore(glyph(248. + f32::from(x) * 2., 2., g));
            }
            b.finish(size, arena)
        };
        let mut b = ChunkBuilder::new();
        b.fore(glyph(248., 16., blue));
        Self {
            atlas: atlas.clone(),
            first: b.finish(size, arena),
            forward: stripes(false),
            reversed: stripes(true),
        }
    }

    fn draw(&self, attempt: u32, frame: &mut Frame) {
        assert_eq!(frame.size(), Size::new(512., 384.));
        assert_eq!(frame.scale().0, 1.);
        assert_eq!(self.atlas.epoch(), 0);
        let slot = frame.slot(Slot::new(Point::default(), Rect::default(), 1.));
        let chunk = match attempt {
            0 => &self.first,
            1..=3 => &self.forward,
            4..=8 => &self.reversed,
            _ => panic!("unexpected extra paint {attempt}"),
        };
        frame.draw(chunk, slot);
    }
}

// sample the private Xvfb root using an external observer process.
// no SDL event is sent. the 512x384 window is centered within 640x480.
fn capture(atlas: &Atlas, attempt: u32) {
    let row: Vec<u8> = if attempt == 8 {
        (0..8u8)
            .rev()
            .flat_map(|i| [32 + i, 0, 0].repeat(2))
            .collect()
    } else {
        [0, 0, 255].repeat(16)
    };
    let expected = row.repeat(16);
    let started = Instant::now();
    loop {
        let output = Command::new("magick")
            .args([
                "import",
                "-silent",
                "-window",
                "root",
                "-crop",
                "16x16+312+232",
                "+repage",
                "-depth",
                "8",
                "rgb:-",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let pixels = output.stdout;
        assert_eq!(pixels.len(), 16 * 16 * 3);
        if pixels == expected {
            std::fs::write(format!("frame-{attempt:02}.rgb"), pixels).unwrap();
            break;
        }
        if !matches!(attempt, 0 | 8) || started.elapsed() >= Duration::from_secs(2) {
            panic!(
                "attempt {attempt} had unexpected pixels: {:?}",
                &pixels[..48]
            );
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(atlas.epoch(), 0);
    let ready = (1..=9).take_while(|&n| atlas.can_reuse(0, n)).count();
    assert_eq!(ready, if attempt == 8 { 9 } else { attempt as usize });
    println!(
        "attempt={attempt} ready_prefix={ready} epoch=0 expected_rgba_bytes={} captured_rgb=768 pixels={}",
        if attempt == 0 { 1024 } else { 262144 },
        if attempt == 8 { "reversed" } else { "blue" }
    );
}
