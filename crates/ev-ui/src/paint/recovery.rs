//! cold glyph retries. a rollover can leave a suffix of a label on
//! the first shelf. only an uninterrupted pass from an empty atlas in
//! paint order can tell us the visible glyphs do not fit.

use ev_draw::atlas::Atlas;
use ev_draw::geom::Rect;

use super::{COLD_GLYPHS, Glyphs, PaintEnv, local_clip, mix, pack, text_clip};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Order {
    #[default]
    Unknown,
    Suffix,
    Natural,
}

#[derive(Default)]
pub(super) struct Recovery {
    demand: Option<u64>,
    // submissions at the last frame boundary or the start of a retry.
    submitted: (u64, u64),
    epoch: u64,
    order: Order,
    other_images: bool,
    app_resets: u8,
    progress: Progress,
    yield_left: u8,
    displaced_at: Option<u64>,
    quiet: u8,
    max_gap: u8,
}

impl Recovery {
    // first observed after a cold pass. a warm frame never samples the
    // packer counters. a previously empty atlas gives a natural trial.
    pub(super) fn first(env: &PaintEnv, epoch: u64, spent: u64) -> Self {
        let (glyphs, images) = env.atlas.submissions();
        Self {
            demand: Some(label_demand(env)),
            submitted: (glyphs.wrapping_sub(spent), images),
            epoch,
            order: if glyphs == spent && images == 0 {
                Order::Natural
            } else {
                Order::Unknown
            },
            ..Self::default()
        }
    }

    pub(super) fn renew(&mut self) {
        self.progress = Progress::default();
        self.app_resets = 0;
    }

    pub(super) fn begin(&mut self, atlas: &Atlas) {
        let epoch = atlas.epoch();
        let submitted = atlas.submissions();
        let changed = epoch != self.epoch;
        let previous = self.submitted.0;
        let incoming = submitted.0.wrapping_sub(previous);
        let images = submitted.1.wrapping_sub(self.submitted.1);
        self.other_images |= images != 0;
        self.progress.incoming(incoming, images);
        self.submitted = submitted;
        // an upload can invalidate our fit test. it cannot renew
        // the window's allowance for retrying the same work.
        if incoming != 0 || changed {
            self.order = Order::Unknown;
        }
        if changed {
            self.progress
                .lost_epoch(atlas.color_overflow_since(self.epoch));
            self.epoch = epoch;
        }
        // unfinished windows spend a full budget. smaller submissions
        // can spoil a fit test but needn't delay a foreground attempt.
        let peers = incoming / COLD_GLYPHS as u64;
        if peers != 0 {
            self.max_gap = self.max_gap.max(self.quiet).max(1);
            self.quiet = 0;
        } else {
            self.quiet = self.quiet.saturating_add(1);
        }
        // only losing our own attempt can grant a peer another turn.
        // end it early if we've seen a longer run of callbacks to this
        // window than we saw between previous bursts of peer work.
        if self.yield_left != 0 {
            self.yield_left -= 1;
            if self.quiet > self.max_gap {
                self.yield_left = 0;
            }
        } else if changed
            && peers != 0
            && let Some(start) = self.displaced_at.replace(submitted.0)
        {
            // estimate one turn per active window from the work done
            // between displacements. don't include this latest burst.
            let budgets = previous.wrapping_sub(start).div_ceil(COLD_GLYPHS as u64);
            self.yield_left = u8::try_from(budgets.saturating_mul(peers + 1)).unwrap_or(u8::MAX);
        }
    }

    pub(super) fn budget(&mut self, env: &PaintEnv) -> usize {
        let demand = label_demand(env);
        if self.demand.replace(demand).is_some_and(|d| d != demand) {
            self.order = Order::Unknown;
            self.yield_left = 0;
            self.displaced_at = None;
        }
        if self.yield_left == 0 { COLD_GLYPHS } else { 0 }
    }

    // several pages can roll over in a single pass. a local writer on
    // the last one cannot rule out an earlier interruption.
    fn order(&self, now: (u64, u64), spent: u64, color: bool) -> Order {
        if now.0.wrapping_sub(self.submitted.0) != spent
            || (color && (self.other_images || now.1 != self.submitted.1))
        {
            Order::Unknown
        } else {
            self.order
        }
    }

    pub(super) fn repair_order(
        &mut self,
        atlas: &Atlas,
        epoch: u64,
        after: u64,
        spent: u64,
    ) -> bool {
        let Some(rollover) = atlas.local_rollover(after) else {
            return false;
        };
        let now = atlas.submissions();
        match self.order(now, spent, atlas.color_overflow_since(self.epoch)) {
            Order::Natural => return false,
            Order::Unknown if after.wrapping_sub(epoch) == 1 => return false,
            _ => {}
        }
        if !rollover.retry() {
            return false;
        }
        // count all interference starting now. the foreground budget
        // still includes the first pass.
        self.submitted = (now.0.wrapping_sub(spent), now.1);
        self.order = Order::Natural;
        self.other_images = false;
        true
    }

    pub(super) fn advance(&mut self, atlas: &Atlas, glyphs: &Glyphs, late: bool) -> bool {
        let epoch = atlas.epoch();
        let now = atlas.submissions();
        let before = std::mem::replace(&mut self.epoch, epoch);
        let rolled = epoch != before;
        let color = rolled && atlas.color_overflow_since(before);
        self.progress.spent += glyphs.spent;
        if rolled {
            self.progress.lost_epoch(color);
        }
        let other_glyphs = now.0.wrapping_sub(self.submitted.0) != glyphs.spent;
        let other_images = now.1 != self.submitted.1;
        let busy = late || other_glyphs || other_images;
        if !self.progress.retry(busy) {
            return false;
        }
        if !late && !glyphs.repair {
            if other_glyphs {
                self.order = Order::Unknown;
            }
            self.other_images |= other_images;
            self.submitted = now;
            return true;
        }
        if atlas.local_rollover(epoch).is_some() {
            if late {
                // app paint can evict an already complete frame each time.
                self.app_resets += 1;
                if self.app_resets >= 4 {
                    return false;
                }
            } else if self.order(now, glyphs.spent, color) == Order::Natural {
                return false;
            }
        }
        self.order = if late || other_glyphs {
            Order::Unknown
        } else {
            Order::Suffix
        };
        self.other_images = other_images;
        self.submitted = now;
        true
    }
}

// a callback can itself cause the uploads that prevent it finishing.
// allow bursts while bounding repeated attempts at the same working set.
// measure cold work across every frame up to the next lost epoch.
#[derive(Default)]
struct Progress {
    spent: u64,
    best: u64,
    burst: u64,
    images: u64,
    stalls: u64,
}

impl Progress {
    // only work between callbacks is independent of this window's
    // retries. remember the largest burst, never sum repeated uploads.
    fn incoming(&mut self, glyphs: u64, images: u64) {
        self.burst = self.burst.max(glyphs);
        self.images = self.images.max(images);
    }

    fn lost_epoch(&mut self, color: bool) {
        // images can only have competed with a color page.
        if color {
            self.burst = self.burst.max(self.images);
        }
        self.images = 0;
        let work = std::mem::take(&mut self.spent);
        if work > self.best {
            self.best = work;
            self.stalls = 0;
        } else {
            self.stalls += 1;
        }
    }

    fn retry(&self, busy: bool) -> bool {
        // scale the stall allowance up to one cold budget for a
        // large independent burst. keep it through the final repair.
        let limit = self.burst.clamp(16, COLD_GLYPHS as u64);
        // if the burst just ended, let the quiet attempt finish.
        self.stalls <= limit || (!busy && self.stalls == limit + 1)
    }
}

// a scroll can expose new ink with the same unit hash, and unrelated
// decoration can change that hash. only recovery frames compare demand.
fn label_demand(env: &PaintEnv) -> u64 {
    let t = env.table;
    let mut h = u64::from(env.scale.to_bits());
    for label in &t.labels {
        let i = label.node as usize;
        let unit = &t.units[t.decl[i].unit as usize];
        if unit.clip.is_empty() {
            continue;
        }
        let rect = Rect::new(
            t.pos[i][0] - unit.origin.x,
            t.pos[i][1] - unit.origin.y,
            t.size[i][0],
            t.size[i][1],
        );
        h = mix(h, env.texts.glyph_rev(label.slot));
        h = mix(h, pack(rect.x, rect.y));
        let (_, lines) = env.texts.parts(label.slot);
        if let Some(clip) = text_clip(rect, lines.size, local_clip(unit)) {
            let bits = |a: f32, b: f32| u64::from(a.to_bits()) << 32 | u64::from(b.to_bits());
            h = mix(h, bits(clip.x, clip.y));
            h = mix(h, bits(clip.w, clip.h));
        }
    }
    h
}
