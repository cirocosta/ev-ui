//! Experimental conservative routing between separately built and
//! displayed scenes. Only a presenter with an event-time display signal
//! can opt in; GPU completion and native swap return do not qualify.

use std::num::NonZeroU64;

use ev_draw::geom::{Point, Rect};
use ev_host::{Pointer, PointerKind, Time};

use crate::id::Id;
use crate::interact::Interaction;
use crate::node::{Table, flag};
use crate::present::Presenter;
use crate::style::Role;

const HISTORY: usize = 4;
const MAX_HITS: usize = 2048;
const MAX_SELECTABLE: usize = 16;

#[derive(Clone, Copy)]
struct Selection {
    id: Id,
    token: NonZeroU64,
    clip: Rect,
    tracking: bool,
}

#[derive(Clone, Copy)]
struct Press {
    serial: u64,
    hit: Option<Hit>,
    selection: Option<NonZeroU64>,
    modal: Option<Id>,
}

#[derive(Clone, Copy, PartialEq)]
struct Hit {
    id: Id,
    rect: Rect,
    clip: Rect,
    flags: u16,
    role: Role,
    focus: Option<Id>,
}

impl Hit {
    fn at(table: &Table, i: usize) -> Self {
        let d = &table.decl[i];
        Self {
            id: d.id,
            rect: table.rect(i),
            clip: table.clip[i],
            flags: table.hot[i].flags,
            role: d.role,
            focus: d.pointer_focus,
        }
    }

    fn matches(self, at: Point) -> bool {
        self.rect.contains(at) && self.clip.contains(at)
    }

    /// Controls whose semantic identity and local mapping the toolkit
    /// knows. A reserved feed/editor surface also has app-owned row or
    /// text geometry: its mere node ID does not prove semantic equality.
    fn stable_control(self) -> bool {
        self.role == Role::Button
            && self.flags & flag::HIT != 0
            && self.flags & (flag::FLOAT | flag::WHEEL | flag::TRACK_POINTER | flag::DRAG_HANDLE)
                == 0
    }
}

#[derive(Default)]
struct Scene {
    serial: u64,
    overflow: bool,
    modal: Option<Id>,
    hits: Vec<(u32, bool, Hit)>,
}

fn modal(table: &Table) -> Option<Id> {
    table.modal_root().map(|i| table.id(i))
}

impl Scene {
    fn save(&mut self, serial: u64, table: &Table) {
        self.serial = serial;
        self.modal = modal(table);
        self.overflow = false;
        self.hits.clear();
        let floor = table.modal_root().map_or(0, |i| table.decl[i].unit);
        for (i, hot) in table.hot.iter().enumerate() {
            if hot.flags & (flag::HIT | flag::FLOAT) == 0 {
                continue;
            }
            let u = table.decl[i].unit;
            if u < floor {
                continue;
            }
            let hit = Hit::at(table, i);
            if hit.rect.is_empty() || hit.clip.is_empty() {
                continue;
            }
            if self.hits.len() == MAX_HITS {
                self.overflow = true;
                self.hits.clear();
                return;
            }
            let Some(unit) = table.units.get(u as usize) else {
                self.overflow = true;
                self.hits.clear();
                return;
            };
            self.hits.push((u, unit.in_float, hit));
        }
    }

    fn hit(&self, at: Point) -> Option<Hit> {
        // Greatest unit/later node wins in each pass, floats first:
        // identical precedence to Table::topmost. max_by_key uses the
        // last matching entry when keys tie.
        self.hits
            .iter()
            .filter(|(_, _, hit)| hit.matches(at))
            .max_by_key(|(unit, floating, _)| (*floating, *unit))
            .map(|(_, _, hit)| *hit)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SelectionHit {
    pub token: NonZeroU64,
    /// Index in the live table, only valid for this private input event.
    pub node: usize,
}

pub(crate) enum Route {
    Ordinary,
    Selection(SelectionHit),
    Reject,
}

#[derive(Default)]
pub(crate) struct SceneGuard {
    scenes: [Scene; HISTORY],
    next: usize,
    current: Option<u64>,
    press: Option<Press>,
    selection: Vec<Selection>,
    pending_selection: Vec<Selection>,
    selection_candidates: usize,
}

impl SceneGuard {
    pub fn begin_paint(&mut self) {
        self.pending_selection.clear();
        self.selection_candidates = 0;
    }

    pub fn reserve_selection(&mut self) -> bool {
        if self.selection_candidates == MAX_SELECTABLE {
            // Too many candidates: fail closed for this frame, without
            // inspecting any more rows or allocating more proof storage.
            self.pending_selection.clear();
            return false;
        }
        self.selection_candidates += 1;
        true
    }

    pub fn note_selection(&mut self, id: Id, token: NonZeroU64, clip: Rect, tracking: bool) {
        self.pending_selection.push(Selection {
            id,
            token,
            clip,
            tracking,
        });
    }

    fn selection_at(&self, hit: Hit, at: Point) -> Option<Selection> {
        if hit.role != Role::List || hit.flags & (flag::FLOAT | flag::DRAG_HANDLE) != 0 {
            return None;
        }
        let mut matches = self.selection.iter().filter(|s| s.id == hit.id);
        let selection = *matches.next()?;
        (matches.next().is_none() && selection.clip.contains(at)).then_some(selection)
    }

    pub fn commit(&mut self, submitted: Option<u64>, table: &Table) {
        self.current = submitted;
        if let Some(serial) = submitted {
            std::mem::swap(&mut self.selection, &mut self.pending_selection);
            self.scenes[self.next].save(serial, table);
            self.next = (self.next + 1) % HISTORY;
        }
    }

    pub fn has_press(&self) -> bool {
        self.press.is_some()
    }

    pub fn invalidate(&mut self) {
        self.current = None;
        self.press = None;
        self.selection.clear();
        for scene in &mut self.scenes {
            scene.serial = 0;
        }
    }

    /// The caller cancels any toolkit press when rejecting the event.
    /// A proved selection goes only to the ordinary toolkit route.
    pub fn route(
        &mut self,
        presenter: &impl Presenter,
        table: &Table,
        p: &Pointer,
        interaction: &Interaction,
        threshold: f32,
    ) -> Route {
        // The packet's button can describe a more recent secondary edge.
        // Motion still advances the toolkit's held primary drag.
        let primary = p
            .button
            .is_none_or(|button| button == ev_host::Button::Left);
        match p.kind {
            PointerKind::Down | PointerKind::Up if primary => {}
            PointerKind::Moved | PointerKind::Entered
                if self.press.is_some()
                    || interaction.pressed.is_some()
                    || p.kind == PointerKind::Moved && p.button == Some(ev_host::Button::Left) => {}
            _ => return Route::Ordinary, // passive hover / independent secondary edges
        }
        if !p.position.0.is_finite() || !p.position.1.is_finite() {
            self.press = None;
            return Route::Reject;
        }
        let Some(serial) = (p.time != Time::default())
            .then(|| presenter.pointer_scene_at(p.time))
            .flatten()
            .filter(|&s| s != 0)
        else {
            self.press = None;
            return Route::Reject;
        };
        let at = Point::new(p.position.0, p.position.1);
        let same_scene = Some(serial) == self.current;
        let live_hit = || table.hit(at).map(|i| Hit::at(table, i));
        let eligible = || {
            let shown = self.scenes.iter().find(|s| s.serial == serial)?;
            if shown.overflow || shown.modal != modal(table) {
                return None;
            }
            let visible = shown.hit(at).filter(|h| h.stable_control())?;
            (Some(visible) == live_hit()).then_some(visible)
        };
        if p.kind == PointerKind::Down {
            self.press = if same_scene {
                let hit = live_hit();
                Some(Press {
                    serial,
                    hit,
                    selection: hit
                        .and_then(|hit| self.selection_at(hit, at))
                        .map(|s| s.token),
                    modal: modal(table),
                })
            } else {
                eligible().map(|hit| Press {
                    serial,
                    hit: Some(hit),
                    selection: None,
                    modal: modal(table),
                })
            };
            return if self.press.is_some() {
                Route::Ordinary
            } else {
                Route::Reject
            };
        }
        let Some(pressed) = self.press else {
            return Route::Reject;
        };
        let route = if same_scene && serial == pressed.serial {
            Route::Ordinary
        } else if let Some(hit) = pressed.hit {
            // A plain control may stay actionable across history. Text
            // selection is narrower: no stale down, click, or drop, and
            // the moved/released event must match the latest built scene.
            if hit.stable_control() && Some(hit) == if same_scene { live_hit() } else { eligible() }
            {
                Route::Ordinary
            } else if same_scene
                && p.kind != PointerKind::Entered
                && pressed.modal == modal(table)
                && interaction.pressed == Some(hit.id)
                && interaction.selection_drag_only(at, threshold, p.kind)
                && let Some(selection) = self.selection_at(hit, at)
                && Some(selection.token) == pressed.selection
                && selection.tracking
                && let Some(node) = table.hit(at)
                && Hit::at(table, node) == hit
            {
                Route::Selection(SelectionHit {
                    token: selection.token,
                    node,
                })
            } else {
                Route::Reject
            }
        } else {
            Route::Reject
        };
        if matches!(route, Route::Reject) || p.kind == PointerKind::Up {
            self.press = None;
        }
        route
    }
}
