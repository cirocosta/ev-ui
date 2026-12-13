//! Real Metal offscreen readbacks with deterministic allocation failures.

use std::sync::Arc;

use super::atlas_pages::AtlasAllocation;
use super::{MetalBlocks, MetalError, MetalRenderer, OffscreenTarget, Present, Target};
use crate::arena::Arena;
use crate::atlas::{Atlas, GlyphKey, GlyphSlot};
use crate::chunk::{Chunk, ChunkBuilder};
use crate::color::{Palette, Rgba};
use crate::frame::{Frame, Slot};
use crate::geom::{Point, Rect, Scale, Size};
use crate::instance::Instance;
use crate::text::FontId;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 20;
const BLACK: Rgba = Rgba::hex(0x0000_00ff);
const GREEN: Rgba = Rgba::hex(0x00ff_00ff);

struct Scene {
    atlas: Atlas,
    arena: Arena,
    renderer: MetalRenderer,
    target: OffscreenTarget,
    frame: Frame,
    chunk: Option<Chunk>,
}

impl Scene {
    fn new(max_pages: u16) -> Option<Self> {
        let Some(device) = MetalRenderer::system_device() else {
            eprintln!("skipped: no Metal device");
            return None;
        };
        let blocks = Arc::new(MetalBlocks::new(device.clone()));
        let arena = Arena::new(blocks.clone(), 256);
        let atlas = Atlas::with_page_limit(256, max_pages);
        let renderer = MetalRenderer::new(device, arena.clone(), blocks, atlas.clone()).unwrap();
        let target = renderer
            .create_offscreen(usize::from(WIDTH), usize::from(HEIGHT))
            .unwrap();
        Some(Self {
            atlas,
            arena,
            renderer,
            target,
            frame: Frame::new(),
            chunk: None,
        })
    }

    fn glyph(&self, id: u32) -> GlyphSlot {
        self.atlas.glyph(key(id), &mut |bitmap| {
            // Each mask needs its own page. The second one seals the batch,
            // and later masks exercise the following batch and page IDs.
            bitmap.width = 192;
            bitmap.height = 160;
            for y in 0..u32::from(bitmap.height) {
                for x in 0..u32::from(bitmap.width) {
                    let ink = ((x / 48) + (y / 40) * 2) % 4 == id % 4;
                    bitmap.data.push(if ink { 255 } else { 0 });
                }
            }
        })
    }

    fn set_glyphs(&mut self, glyphs: &[GlyphSlot]) {
        let size = Size::new(f32::from(WIDTH), f32::from(HEIGHT));
        self.frame.begin(size, Scale(1.0), BLACK);
        let mut builder = ChunkBuilder::new();
        for (index, &glyph) in (0u16..).zip(glyphs) {
            let rect = Rect::new(f32::from(index * 20 + 2), 2.0, 16.0, 16.0);
            builder.fore(Instance::image_glyph(rect, glyph, GREEN.into()));
        }
        let chunk = builder.finish(size, &self.arena);
        let slot = self
            .frame
            .slot(Slot::new(Point::new(0.0, 0.0), Rect::default(), 1.0));
        self.frame.draw(&chunk, slot);
        self.chunk = Some(chunk);
    }

    fn render(&mut self) -> Result<Vec<u8>, MetalError> {
        self.renderer.render_to(
            &self.frame,
            &Palette::default(),
            Target::Offscreen(&mut self.target),
            Present::Now,
        );
        if let Some(error) = self.renderer.take_error() {
            return Err(error);
        }
        self.target.read()
    }

    fn fail(&mut self, allocation: AtlasAllocation) {
        let serial = self.renderer.submitted_serial();
        self.renderer.pages.fail = Some(allocation);
        let error = self.render().expect_err("fault must skip this frame");
        assert_eq!(
            error.to_string(),
            format!("injected atlas {allocation:?} failure")
        );
        assert_eq!(self.renderer.submitted_serial(), serial);
        eprintln!("{error} without submitting serial {serial}");
    }

    fn assert_recovery(&mut self, control: &mut Self) {
        let expected = control.render().unwrap();
        let expected_ink = ink(&expected);
        assert!(expected_ink > 0, "the healthy control must draw glyphs");
        let previous = self.renderer.submitted_serial();
        let recovered = self.render().unwrap();
        let uploaded = self.renderer.last_atlas_cost().uploaded_bytes;
        assert_eq!(self.renderer.submitted_serial(), previous + 1);
        eprintln!(
            "recovery uploaded {uploaded} bytes, drew {} of {expected_ink} expected ink pixels",
            ink(&recovered)
        );
        assert_pixels(&recovered, &expected, "recovered glyphs");
        let warm = self.render().unwrap();
        assert_pixels(&warm, &expected, "unchanged warm glyphs");
        assert_eq!(self.renderer.last_atlas_cost().uploaded_bytes, 0);
    }
}

fn key(glyph: u32) -> GlyphKey {
    GlyphKey {
        font: FontId(0),
        glyph,
        size_q: 64,
        subpixel: 0,
    }
}

fn pixels(bytes: &[u8]) -> &[[u8; 4]] {
    let (pixels, trailing) = bytes.as_chunks();
    let empty: &[u8] = &[];
    assert_eq!(trailing, empty);
    pixels
}

fn ink(bytes: &[u8]) -> usize {
    pixels(bytes).iter().filter(|pixel| pixel[1] != 0).count()
}

fn assert_pixels(actual: &[u8], expected: &[u8], label: &str) {
    assert_eq!(actual.len(), expected.len());
    let different = pixels(actual)
        .iter()
        .zip(pixels(expected))
        .filter(|(got, want)| got != want)
        .count();
    assert_eq!(different, 0, "{label}: {different} differing pixels");
}

fn page_retry(allocation: AtlasAllocation) {
    let Some(mut scene) = Scene::new(8) else {
        return;
    };
    let mut control = Scene::new(8).unwrap();
    let slots = [scene.glyph(0), scene.glyph(1), scene.glyph(2)];
    scene.set_glyphs(&slots);
    scene.fail(allocation);

    // This batch was still with the producer when the first draw failed.
    scene.set_glyphs(&[slots[0], slots[1], slots[2], scene.glyph(3)]);
    control.set_glyphs(&[
        control.glyph(0),
        control.glyph(1),
        control.glyph(2),
        control.glyph(3),
    ]);
    scene.assert_recovery(&mut control);
}

#[test]
fn first_page_failure_preserves_queued_glyphs() {
    page_retry(AtlasAllocation::Page(0));
}

#[test]
fn a_held_hole_does_not_make_retained_glyphs_cold_forever() {
    let Some(mut scene) = Scene::new(8) else {
        return;
    };
    scene.renderer.set_atlas_quota(0);
    let earlier = scene.glyph(0);
    scene.glyph(1);
    let later = scene.glyph(2);
    // split the glyphs over two blocks. neither the split nor an unrelated
    // reclamation changes the identity of the retained glyphs.
    scene.set_glyphs(&[later; 257]);
    let expected = scene.render().unwrap();
    assert!(ink(&expected) > 0);
    assert_eq!(scene.renderer.last_atlas_cost().uploaded_bytes, 192 * 160);
    assert_eq!(scene.frame.fore().len(), 2);
    drop(scene.arena.upload(&[Instance::default()]));
    scene.renderer.discard_frame(&mut Frame::new());
    assert_eq!(scene.arena.stats().pending, 0);
    let before = &scene.renderer.demand;
    let (visits, sorts) = (before.visits, before.sorts);
    assert_eq!((visits, sorts), (257, 1));
    let start = ev_gauge::alloc::thread_counts().0;
    for _ in 0..16 {
        assert!(!scene.renderer.upload_atlas(&scene.frame).unwrap());
        assert_eq!(scene.renderer.last_atlas_cost().uploaded_bytes, 0);
    }
    let allocs = ev_gauge::alloc::thread_counts().0 - start;
    let demand = &scene.renderer.demand;
    let visits = demand.visits - visits;
    let sorts = demand.sorts - sorts;
    eprintln!(
        "16 warm atlas attempts, {visits} retained visits, {sorts} sorts, {allocs} allocations"
    );
    assert_eq!((visits, sorts, allocs), (0, 0, 0));
    assert_pixels(&scene.render().unwrap(), &expected, "warm sparse glyphs");

    // a new span still has the same highest slot, but also needs the hole.
    scene.set_glyphs(&[earlier, later]);
    scene.fail(AtlasAllocation::Page(0));
    assert_eq!(ink(&scene.render().unwrap()), 128);
    assert_eq!(
        scene.renderer.last_atlas_cost().uploaded_bytes,
        2 * 192 * 160
    );
}

#[test]
fn a_warm_sparse_frame_still_observes_a_reset() {
    let Some(mut scene) = Scene::new(3) else {
        return;
    };
    scene.renderer.set_atlas_quota(0);
    scene.glyph(0);
    scene.glyph(1);
    let later = scene.glyph(2);
    scene.set_glyphs(&[later]);
    assert_eq!(ink(&scene.render().unwrap()), 64);
    let fresh = scene.glyph(3);
    assert_eq!(scene.atlas.epoch(), 1);
    assert_eq!(ink(&scene.render().unwrap()), 0);
    assert_eq!(scene.renderer.last_atlas_cost().uploaded_bytes, 0);
    scene.set_glyphs(&[fresh]);
    assert_eq!(ink(&scene.render().unwrap()), 64);
}

#[test]
fn failure_after_one_page_preserves_page_ids() {
    page_retry(AtlasAllocation::Page(1));
}

#[test]
fn a_failed_draw_can_spend_most_of_its_upload_allowance_before_retry() {
    let Some(mut scene) = Scene::new(8) else {
        return;
    };
    let image = [255, 0, 0, 255].repeat(128 * 128);
    let slots = std::array::from_fn::<_, 5, _>(|_| scene.atlas.image(128, 128, &image));
    scene.set_glyphs(&slots);
    scene.fail(AtlasAllocation::Page(3));
    assert_eq!(
        scene.renderer.last_atlas_cost().uploaded_bytes,
        3 * image.len()
    );
    assert_eq!(scene.renderer.batches.len(), 1);

    // the next attempt must belong to a fresh opportunity. even with no
    // background quota these two visible pages take another 128 KiB.
    scene.renderer.set_atlas_quota(0);
    scene.render().unwrap();
    assert_eq!(
        scene.renderer.last_atlas_cost().uploaded_bytes,
        2 * image.len()
    );
}

#[test]
fn entry_growth_failure_preserves_pending_work() {
    let Some(mut scene) = Scene::new(8) else {
        return;
    };
    let mut control = Scene::new(8).unwrap();
    for target in [&mut scene, &mut control] {
        let warm = target.glyph(0);
        target.set_glyphs(&[warm]);
        assert_eq!(ink(&target.render().unwrap()), 64);
        for id in 1..4096 {
            target.atlas.glyph(key(id), &mut |_| {});
        }
        target.set_glyphs(&[
            warm,
            target.glyph(4096),
            target.glyph(4097),
            target.glyph(4098),
        ]);
    }
    scene.fail(AtlasAllocation::Grow);
    scene.assert_recovery(&mut control);
}

#[test]
fn reset_allocation_failure_keeps_the_new_epoch_pending() {
    let Some(mut scene) = Scene::new(2) else {
        return;
    };
    let mut control = Scene::new(2).unwrap();
    for target in [&mut scene, &mut control] {
        let old = target.glyph(0);
        let other = target.glyph(1);
        target.set_glyphs(&[old, other]);
        assert_eq!(ink(&target.render().unwrap()), 128);
        let fresh = target.glyph(2);
        assert_eq!(target.atlas.epoch(), 1);
        target.set_glyphs(&[old, fresh]);
    }
    scene.fail(AtlasAllocation::Reset);
    scene.assert_recovery(&mut control);
}

#[test]
fn an_applied_prefix_stays_applied_while_the_following_batch_retries() {
    let Some(mut scene) = Scene::new(8) else {
        return;
    };
    let mut control = Scene::new(8).unwrap();
    for target in [&mut scene, &mut control] {
        target.set_glyphs(&[
            target.glyph(0),
            target.glyph(1),
            target.glyph(2),
            target.glyph(3),
        ]);
    }
    // Two masks fit in 64 KiB when staged tight, but their full shelf runs
    // exhaust the quota even on a retry.
    scene.renderer.set_atlas_quota(64 * 1024);
    scene.fail(AtlasAllocation::Page(2));
    let two_pages = 2 * 192 * 160;
    assert_eq!(scene.renderer.last_atlas_cost().uploaded_bytes, two_pages);
    assert_eq!(scene.renderer.batches.len(), 1);

    scene.glyph(4);
    scene.fail(AtlasAllocation::Page(2));
    assert_eq!(scene.renderer.last_atlas_cost().uploaded_bytes, 0);
    assert_eq!(scene.renderer.batches.len(), 1);

    let expected = control.render().unwrap();
    let recovered = scene.render().unwrap();
    assert_pixels(&recovered, &expected, "recovered prefix and suffix");
    // The retried batch alone spent the quota. Its successor is still with
    // the producer because no slot in this frame needs it.
    assert_eq!(scene.renderer.last_atlas_cost().uploaded_bytes, two_pages);

    scene.renderer.set_atlas_quota(0);
    let warm = scene.render().unwrap();
    assert_pixels(&warm, &expected, "unchanged prefix and suffix");
    assert_eq!(scene.renderer.last_atlas_cost().uploaded_bytes, 0);
}

#[test]
fn a_new_epoch_supersedes_a_detached_batch_even_at_zero_quota() {
    let Some(mut scene) = Scene::new(2) else {
        return;
    };
    let mut control = Scene::new(2).unwrap();
    let old = [scene.glyph(0), scene.glyph(1)];
    scene.set_glyphs(&old);
    scene.fail(AtlasAllocation::Page(1));

    scene.renderer.set_atlas_quota(0);
    scene.renderer.pages.fail = Some(AtlasAllocation::Page(1));
    let fresh = scene.glyph(2);
    assert_eq!(scene.atlas.epoch(), 1);

    // The frame names only old slots, but must still apply the new reset.
    let stale = scene.render().unwrap();
    assert_eq!(ink(&stale), 0);
    assert_eq!(scene.renderer.last_atlas_cost().uploaded_bytes, 192 * 160);
    assert_eq!(
        scene.renderer.pages.fail,
        Some(AtlasAllocation::Page(1)),
        "the obsolete second page was never retried"
    );

    control.glyph(0);
    control.glyph(1);
    let expected = control.glyph(2);
    control.set_glyphs(&[expected]);
    scene.set_glyphs(&[fresh]);
    scene.assert_recovery(&mut control);
}

fn epoch_advance_during_replay(fail_reset: bool) {
    let Some(mut scene) = Scene::new(2) else {
        return;
    };
    scene.renderer.set_atlas_quota(0);
    let old = [scene.glyph(0), scene.glyph(1)];
    scene.set_glyphs(&old);
    scene.fail(AtlasAllocation::Page(1));

    let producer = scene.atlas.clone();
    scene.renderer.before_retry_take = Some(Box::new(move || {
        // the solid mask needs a different key from the patterned
        // glyph compared against the control after this reset.
        producer.glyph(key(3), &mut |bitmap| {
            bitmap.width = 192;
            bitmap.height = 160;
            bitmap.data.resize(192 * 160, 255);
        });
        assert_eq!(producer.epoch(), 1);
    }));

    if fail_reset {
        scene.fail(AtlasAllocation::Reset);
    }
    let old_only = scene.render().unwrap();
    let obsolete_ink = ink(&old_only);
    eprintln!("old-slot frame after producer reset drew {obsolete_ink} stale ink pixels");
    assert_eq!(obsolete_ink, 0, "the frame must apply the new reset");
    let applied_pages = if fail_reset { 1 } else { 3 };
    assert_eq!(
        scene.renderer.last_atlas_cost().uploaded_bytes,
        applied_pages * 192 * 160
    );

    let mut control = Scene::new(2).unwrap();
    let fresh = scene.glyph(2);
    let expected = control.glyph(2);
    scene.set_glyphs(&[fresh]);
    control.set_glyphs(&[expected]);
    scene.assert_recovery(&mut control);
}

#[test]
fn an_epoch_advance_during_replay_applies_the_reset_before_drawing() {
    epoch_advance_during_replay(false);
}

#[test]
fn an_epoch_advance_during_replay_retries_a_failed_reset() {
    epoch_advance_during_replay(true);
}
