//! Work hints for an externally positioned surface. They are not presentation.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ev_draw::geom::{Rect, Scale};

use super::{Prepare, RowList, Surface, SurfaceLayout};
use crate::SpanViewport;

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    instance: u64,
    work: u64,
    index: u64,
    width: u32,
    scale: u32,
    atlas: u64,
}

pub(super) struct External {
    instance: u64,
    work: u64,
    index: u64,
    placed: Option<Stamp>,
    // declaration and resolved exposure when sibling work moved the span.
    exposed: Option<(SurfaceWorkArea, SurfaceWorkArea)>,
}

impl External {
    pub fn new() -> Self {
        Self {
            instance: NEXT_INSTANCE
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .expect("surface instance exhausted"),
            work: 0,
            index: 0,
            placed: None,
            exposed: None,
        }
    }
    pub fn invalidate_work(&mut self) {
        self.work = self.work.checked_add(1).expect("surface work exhausted");
        self.placed = None;
        self.exposed = None;
    }
    pub fn index_revision(&self) -> u64 {
        self.index
    }
    pub fn index_changed(&mut self) {
        self.index = self.index.checked_add(1).expect("surface index exhausted");
    }
}

/// One completed work pass. Consumed by placement, never presentation itself.
/// A second work pass, indexed mutation or ordinary layout invalidates it.
pub struct SurfaceWork {
    stamp: Stamp,
    claimed: bool,
    declared: SurfaceWorkArea,
}

/// Work no longer matches this surface, atlas or final shaping geometry.
#[derive(Debug, PartialEq, Eq)]
pub struct ExternalStale;

/// A bounded prepare window chosen before final page resolution.
/// No rectangle or paint/hit capability is exposed. Placement may expose
/// different rows after prepares update the index's exact heights.
#[derive(Clone, Copy, PartialEq)]
pub struct SurfaceWorkArea {
    pub(crate) width: f32,
    pub(crate) scale: Scale,
    pub(crate) y: f32,
    pub(crate) height: f32,
    pub(crate) offset: f64,
    pub(crate) visible: bool,
}

impl SurfaceWorkArea {
    /// Final pixel-snapped full shaping width, independent of clipping.
    pub fn full_width(&self) -> f32 {
        self.width
    }
    /// Scale used to choose the prepare window and its full width.
    pub fn scale(&self) -> Scale {
        self.scale
    }
    /// Estimated exposed height; not final presentation geometry.
    pub fn view_height(&self) -> f32 {
        self.height
    }
    /// Estimated content position at the prepare window's top.
    pub fn content_offset(&self) -> f64 {
        self.offset
    }
    /// whether the span intersects the page before height updates. a
    /// zero-height origin inside the page qualifies for measurement.
    pub fn is_visible(&self) -> bool {
        self.visible
    }
}

impl<L: RowList, P: Prepare<Row = L::Row>> Surface<L, P> {
    fn external_stamp(&self) -> Stamp {
        let (width, scale) = self.keys();
        Stamp {
            instance: self.external.instance,
            work: self.external.work,
            index: self.external.index,
            width,
            scale,
            atlas: self.atlas_epoch(),
        }
    }

    /// Absorbs and prepares once against a nonpresentable work window.
    /// Read live `content_extent` after all surfaces finish work, then freeze
    /// indexed mutations through final page resolution and placement.
    pub fn work_external(&mut self, area: &SurfaceWorkArea, budget: Duration) -> SurfaceWork {
        // a sibling can repeat the same provisional estimate every frame.
        // consume the last exposure once so a retry actually admits work.
        let declared = *area;
        let area = self
            .external
            .exposed
            .filter(|(previous, _)| *previous == declared)
            .map_or(declared, |(_, resolved)| resolved);
        self.external.invalidate_work();
        self.viewport = Rect::new(0.0, area.y, area.width, area.height);
        self.scale = area.scale;
        self.epoch = self.atlas_epoch();
        self.absorb();
        self.set_external_offset(area.offset);
        let scroll = self.settle();
        let claimed = if area.visible && area.height > 0.0 {
            self.prepare_visible(scroll, budget).1
        } else {
            self.view.clear();
            self.view.scroll = scroll;
            if area.visible {
                // the span can grow before any row has a pixel to draw.
                self.view.measure = 0..self.index.len();
            }
            false
        };
        self.schedule(0);
        self.plan_sweep();
        self.sweep_step();
        self.warm_dirty = self.replan;
        SurfaceWork {
            stamp: self.external_stamp(),
            claimed,
            declared,
        }
    }

    /// Publishes final geometry only: no absorb, prepare or scheduling.
    /// Stale work empties presentation; request a new frame on error.
    /// on success call [`Self::request_progress`] while painting the
    /// visible placement. [`crate::SurfaceView::paint_in_flow`] handles
    /// this automatically.
    #[allow(clippy::needless_pass_by_value)] // consuming work prevents placement replay
    pub fn place_external(
        &mut self,
        work: SurfaceWork,
        span: SpanViewport,
        scale: Scale,
    ) -> Result<SurfaceLayout, ExternalStale> {
        if work.stamp != self.external_stamp()
            || span.full_width.to_bits() != work.stamp.width
            || scale.0.to_bits() != work.stamp.scale
        {
            self.clear_external();
            return Err(ExternalStale);
        }
        self.viewport = Rect::new(span.origin_x, span.clip.y, span.full_width, span.clip.h);
        self.set_external_offset(span.content_offset);
        let scroll = self.settle();
        let immediate = if span.clip.w <= 0.0 {
            self.collapse();
            false
        } else {
            self.pick_view(scroll);
            if span.clip.is_empty() {
                self.view.measure = 0..self.index.len();
            }
            let (_, _, immediate) = self.frame_demand(work.claimed);
            // placement can expose a skipped estimate beyond the work
            // interval. it has no placeholder to report the missing job.
            let measure = &self.view.measure;
            let immediate = immediate
                || (self.waiting.is_empty()
                    && !measure.is_empty()
                    // zero budget only checks the new edges for expired
                    // attempts. retry work belongs to the next work pass.
                    && (self.index.enter_measurements(&mut self.measurement_window, measure, 0)
                        || self
                            .index
                            .unmeasured(measure.start, self.keys())
                            .is_some_and(|at| at.index() < measure.end)));
            self.present_external();
            self.shown_view = span.clip;
            immediate
        };
        let awaiting_worker = !self.waiting.is_empty();
        #[allow(clippy::cast_possible_truncation)] // SurfaceLayout's floats are diagnostic
        let layout = SurfaceLayout {
            needs_frame: immediate || awaiting_worker,
            awaiting_worker,
            content_height: self.content_extent() as f32,
            scroll: scroll as f32,
            rows_in_view: self.view.range(),
            visible_rows: u32::try_from(self.shown.len()).expect("visible row count"),
            placeholders: self.shown_placeholders(),
        };
        self.dirty = true; // normal layout must not reuse external geometry
        self.last = layout.clone();
        self.external.placed = Some(work.stamp);
        let resolved = SurfaceWorkArea {
            width: span.full_width,
            scale,
            y: span.clip.y,
            height: span.clip.h,
            visible: span.clip.w > 0.0,
            offset: span.content_offset,
        };
        if resolved.visible && work.declared != resolved {
            self.external.exposed = Some((work.declared, resolved));
        }
        self.pool.apply(&mut self.batch);
        Ok(layout)
    }

    /// Checks the last successful placement, not an unconsumed work token.
    /// On false, presentation is empty and the caller should request a frame.
    /// A caller must also require its own successful placement THIS frame;
    /// unsupported/no-area branches must never reuse old shown paint or hits.
    pub fn external_current(&mut self) -> bool {
        if self.external.placed == Some(self.external_stamp()) {
            true
        } else {
            self.clear_external();
            false
        }
    }

    pub(crate) fn clear_external(&mut self) {
        self.external.placed = None;
        self.external.exposed = None;
        self.collapse();
        self.pool.apply(&mut self.batch);
    }
}
