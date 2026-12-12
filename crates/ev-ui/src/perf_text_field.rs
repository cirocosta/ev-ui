//! Perf cases of the text field, for `ev-gauge`, under the `perf`
//! feature (registered in `perf::CASES`).
//!
//! Every sample is one full frame through the driver (input, build,
//! layout, hash, paint, null render) with the fixed-metrics shaper and a
//! focused field. Work that keeps the fixture the same size (the
//! backspace after a typed character) runs between samples, not in them.
//!
//! About allocation: a frame that changes what the input method must
//! know (the caret moved, the selection grew) hands the host a fresh
//! `TextInput`, which owns its text, and the driver keeps a copy to
//! compare with the next one: those two allocations are the cost of the
//! host's interface, and why `ui.field.caret` and `ui.field.select_drag`
//! are not declared `zero_alloc`. `ui.field.steady` is, and the
//! `text_field_no_alloc` test pins the counts.

// fixture arithmetic on counts far below any precision limit
#![allow(clippy::cast_precision_loss)]

use std::fmt::Write as _;
use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::render::NullRenderer;
use ev_draw::text::FixedShaper;
use ev_gauge::Run;
use ev_host::{
    Event, Key, KeyEvent, KeyState, Modifiers, Pointer, PointerKind, Script, TextEvent, Time,
    WindowId, WindowOptions,
};

use crate::{App, Driver, Id, NullPresenter, TextFieldState, TextFieldStyle, Theme, Ui};

const SAMPLES: usize = 300;
const WIDTH: f32 = 600.0;
const HEIGHT: f32 = 400.0;
const FIELD: Id = Id::new("composer");

struct Composer {
    state: TextFieldState,
    style: TextFieldStyle,
}

impl App for Composer {
    fn build(&mut self, ui: &mut Ui) {
        ui.text_field(FIELD, &mut self.state, "Message", &self.style);
    }
}

type Bench = Script<Driver<Composer, NullPresenter>>;

/// A focused composer holding `draft`, with the caret at `caret`.
fn bench(draft: &str, caret: usize) -> (Bench, WindowId) {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 16);
    let atlas = Atlas::default();
    let renderer = NullRenderer::new(arena.clone(), heap, atlas.clone());
    let shaper = Arc::new(FixedShaper);
    let theme = Theme::dark(&*shaper);
    let style = TextFieldStyle::from_theme(&theme);
    let options = WindowOptions {
        size: (WIDTH, HEIGHT),
        ..WindowOptions::default()
    };
    let mut state = TextFieldState::new();
    state.set_text(draft);
    state.select(caret, caret);
    let driver = Driver::new(
        Composer { state, style },
        NullPresenter(renderer),
        shaper,
        atlas,
        arena,
        options,
        theme,
    );
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    script.send(
        window,
        Event::Resized {
            size: (WIDTH, HEIGHT),
            scale: 2.0,
        },
    );
    settle(&mut script, window);
    // a press inside the field focuses it
    for kind in [PointerKind::Down, PointerKind::Up] {
        script.send(window, pointer(kind, 20.0, 12.0));
    }
    settle(&mut script, window);
    (script, window)
}

fn settle(script: &mut Bench, window: WindowId) {
    while script.frame(window) {}
}

fn pointer(kind: PointerKind, x: f32, y: f32) -> Event {
    Event::Pointer(Pointer {
        kind,
        position: (x, y),
        button: Some(ev_host::Button::Left),
        clicks: 1,
        modifiers: Modifiers::NONE,
        time: Time::default(),
    })
}

fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key(KeyEvent {
        state: KeyState::Down,
        key,
        modifiers,
        code: ev_host::code::UNKNOWN,
        repeat: false,
        text: None,
        time: Time::default(),
    })
}

fn commit(text: &str) -> Event {
    Event::Text(TextEvent::Commit(text.to_owned()), Time::default())
}

/// `chars` characters of words, in lines of about `per_line`.
fn draft(chars: usize, per_line: usize) -> String {
    let mut text = String::with_capacity(chars + per_line);
    let mut line = 0;
    let mut n = 0;
    while text.len() < chars {
        let word = ["alpha", "beta", "gamma", "delta", "epsilon"][n % 5];
        n += 1;
        if line + word.len() + 1 > per_line {
            text.push('\n');
            line = 0;
        }
        let _ = write!(text, "{word} ");
        line += word.len() + 1;
    }
    text.truncate(chars);
    text
}

/// Draws a few frames of the kind the case samples, so buffers are at
/// their final size.
fn warm(script: &mut Bench, window: WindowId, mut frame: impl FnMut(&mut Bench, WindowId, usize)) {
    for n in 0..40 {
        frame(script, window, n);
    }
}

fn step(script: &mut Bench, window: WindowId, event: Event) {
    script.send(window, event);
    script.frame(window);
}

/// A frame that changes nothing: the window becomes visible again.
fn nudge(script: &mut Bench, window: WindowId) {
    script.send(window, Event::Visibility(true));
    script.frame(window);
}

/// A focused field that nothing happens to: the caret is solid.
pub fn steady(run: &mut Run) {
    let text = draft(200, 40);
    let (mut script, window) = bench(&text, 100);
    warm(&mut script, window, |s, w, _| nudge(s, w));
    for _ in 0..SAMPLES {
        run.sample(|| nudge(&mut script, window));
    }
}

/// The caret moves one character.
pub fn caret(run: &mut Run) {
    let text = draft(200, 40);
    let (mut script, window) = bench(&text, 100);
    let left_right = |n: usize| {
        key(
            if n.is_multiple_of(2) {
                Key::Left
            } else {
                Key::Right
            },
            Modifiers::NONE,
        )
    };
    warm(&mut script, window, |s, w, n| step(s, w, left_right(n)));
    for n in 0..SAMPLES {
        run.sample(|| step(&mut script, window, left_right(n)));
    }
}

/// One character typed into a 200-character draft.
pub fn typing(run: &mut Run) {
    let text = draft(200, 40);
    let (mut script, window) = bench(&text, text.len());
    let backspace = key(Key::Backspace, Modifiers::NONE);
    warm(&mut script, window, |s, w, _| {
        step(s, w, commit("x"));
        step(s, w, backspace.clone());
    });
    for _ in 0..SAMPLES {
        run.sample(|| step(&mut script, window, commit("x")));
        step(&mut script, window, backspace.clone());
    }
}

/// One character typed at the end of a 64 KiB draft. The field shapes by
/// paragraph, so only the paragraph typed in is shaped again and only the
/// paragraphs in view are given to the toolkit.
pub fn typing_64k(run: &mut Run) {
    let text = draft(64 * 1024, 80);
    let (mut script, window) = bench(&text, text.len());
    let backspace = key(Key::Backspace, Modifiers::NONE);
    warm(&mut script, window, |s, w, _| {
        step(s, w, commit("x"));
        step(s, w, backspace.clone());
    });
    for _ in 0..SAMPLES {
        run.sample(|| step(&mut script, window, commit("x")));
        step(&mut script, window, backspace.clone());
    }
    run.note("shaped", f64::from(script.handler().stats().texts_shaped));
    run.note("nodes", f64::from(script.handler().stats().nodes));
}

/// A 64 KiB draft of `paragraphs` paragraphs of the same length, so a
/// case can vary the paragraph count at a fixed byte length.
fn paragraphs(paragraphs: usize) -> String {
    const BYTES: usize = 64 * 1024;
    let each = BYTES / paragraphs;
    let mut text = String::with_capacity(BYTES + paragraphs);
    for k in 0..paragraphs {
        if k > 0 {
            text.push('\n');
        }
        let mut para = draft(each.saturating_sub(1).max(1), usize::MAX);
        para.truncate(each.saturating_sub(1).max(1));
        text.push_str(&para);
    }
    text
}

/// One character typed at the end of the middle paragraph of a 64 KiB
/// draft of `count` paragraphs; the backspace that undoes it runs between
/// samples. It records what a sample allocates, which is where the cost
/// of the paragraph table shows.
fn typing_in_middle(run: &mut Run, count: usize) {
    let text = paragraphs(count);
    let middle = text
        .match_indices('\n')
        .nth(count / 2)
        .map_or(text.len() / 2, |(at, _)| at);
    let (mut script, window) = bench(&text, middle);
    // the focus click in bench also moved the caret.
    script.handler_mut().app_mut().state.select(middle, middle);
    nudge(&mut script, window);
    let backspace = key(Key::Backspace, Modifiers::NONE);
    warm(&mut script, window, |s, w, _| {
        step(s, w, commit("x"));
        step(s, w, backspace.clone());
    });
    let mut build = [0; SAMPLES];
    let mut paint = [0; SAMPLES];
    let mut emitted = [0; SAMPLES];
    let mut shaped = 0;
    for i in 0..SAMPLES {
        run.sample(|| step(&mut script, window, commit("x")));
        let stats = script.handler().stats();
        build[i] = stats.phases.build;
        paint[i] = stats.phases.paint;
        emitted[i] = stats.instances_emitted;
        shaped = stats.texts_shaped;
        step(&mut script, window, backspace.clone());
    }
    build.sort_unstable();
    paint.sort_unstable();
    emitted.sort_unstable();
    let rank = |pct: usize| (pct * SAMPLES).div_ceil(100) - 1;
    run.note("build_p95_us", build[rank(95)] as f64 / 1000.0);
    run.note("build_p99_us", build[rank(99)] as f64 / 1000.0);
    run.note("build_max_us", build[SAMPLES - 1] as f64 / 1000.0);
    run.note("paint_p95_us", paint[rank(95)] as f64 / 1000.0);
    run.note("paint_p99_us", paint[rank(99)] as f64 / 1000.0);
    run.note("paint_max_us", paint[SAMPLES - 1] as f64 / 1000.0);
    run.note("emitted_p95", f64::from(emitted[rank(95)]));
    run.note("paragraphs", count as f64);
    run.note("shaped", f64::from(shaped));
}

pub fn typing_64k_p1(run: &mut Run) {
    typing_in_middle(run, 1);
}

pub fn typing_64k_p64(run: &mut Run) {
    typing_in_middle(run, 64);
}

pub fn typing_64k_p1024(run: &mut Run) {
    typing_in_middle(run, 1024);
}

pub fn typing_64k_p8192(run: &mut Run) {
    typing_in_middle(run, 8192);
}

/// A drag extends the selection across lines: the pointer alternates
/// between two lines of the draft.
pub fn select_drag(run: &mut Run) {
    let text = draft(400, 40);
    let (mut script, window) = bench(&text, 0);
    script.send(window, pointer(PointerKind::Down, 20.0, 12.0));
    settle(&mut script, window);
    let to = |n: usize| {
        let y = if n.is_multiple_of(2) {
            12.0 + 3.0 * 18.0
        } else {
            12.0 + 18.0
        };
        pointer(PointerKind::Moved, 150.0 + (n % 7) as f32 * 6.0, y)
    };
    warm(&mut script, window, |s, w, n| step(s, w, to(n)));
    for n in 0..SAMPLES {
        run.sample(|| step(&mut script, window, to(n)));
    }
}

/// consecutive live-resize frames. each frame lays out at the viewport
/// width from the previous frame, so prime the first width before timing.
pub fn resize<const PARAGRAPHS: usize>(run: &mut Run) {
    let text = if PARAGRAPHS == 1 {
        draft(64 * 1024, 128 * 1024)
    } else {
        // 63 bytes per hard line plus the final empty paragraph
        "alpha beta gamma delta epsilon alpha beta gamma delta epsilon \n".repeat(PARAGRAPHS)
    };
    let middle = text.len() / 2;
    let (mut script, window) = bench(&text, middle);
    let style = script.handler().app().style;
    let inset =
        style.padding.left + style.padding.right + style.border.map_or(0.0, |(w, _)| w * 2.0);
    script.handler_mut().app_mut().state.select(middle, middle);
    let resize = |width| Event::Resized {
        size: (width + inset, HEIGHT),
        scale: 2.0,
    };
    step(&mut script, window, resize(480.0));
    let mut peak = 0;
    for i in 0..SAMPLES {
        let width = if i.is_multiple_of(2) { 560.0 } else { 480.0 };
        run.sample(|| step(&mut script, window, resize(width)));
        peak = peak.max(script.handler().stats().texts_wrapped);
    }
    run.note("wrapped_max", f64::from(peak));
}
