//! A steady focused frame allocates nothing, and neither does a frame
//! that moves the caret or extends the selection, apart from the one
//! `TextInput` that tells the host about it (the host takes it by value,
//! and the driver keeps a copy to compare with the next).
//!
//! This is its own test target, not a module of the combined binary: it
//! installs a global allocator that counts allocations, which no other
//! test may share.

// tests build their fixtures with plain arithmetic and formatting
#![allow(
    clippy::format_collect,
    clippy::cast_precision_loss,
    clippy::similar_names
)]

#[path = "ui/common/mod.rs"]
mod common;

use common::events::key_down_with;
use common::field::*;
use ev_gauge::alloc::{Counting, thread_counts};
use ev_host::{Event, Key};

#[global_allocator]
static ALLOC: Counting = Counting;

fn allocations<R>(work: impl FnOnce() -> R) -> (u64, R) {
    let before = thread_counts().0;
    let value = work();
    (thread_counts().0 - before, value)
}

fn draft() -> String {
    (0..30)
        .map(|i| format!("line {i} with some words in it\n"))
        .collect()
}

fn warm(f: &mut Field) {
    f.focus();
    f.set(&draft(), 40, 40);
    // the buffers reach their final size
    for _ in 0..40 {
        f.rig.send(Event::Visibility(true));
        f.rig.frame();
    }
    for i in 0..20 {
        let key = if i % 2 == 0 { Key::Right } else { Key::Left };
        f.rig.send(key_down_with(key, NONE));
        f.rig.frame();
    }
    // a selection over several lines sizes the rectangle buffers
    for key in [Key::Down, Key::Down, Key::Down, Key::Up, Key::Up, Key::Up] {
        f.rig.send(key_down_with(key, SHIFT));
        f.rig.frame();
    }
    f.rig.send(key_down_with(Key::Left, NONE));
    f.rig.frame();
}

#[test]
fn editing_a_restored_draft_does_not_reallocate_the_document() {
    let text = "a paragraph of draft text\n".repeat(40_000);
    let note = "one more detail ".repeat(64);
    for limit in [None, Some(text.len() + note.len())] {
        let mut state =
            limit.map_or_else(ev_ui::TextFieldState::new, ev_ui::TextFieldState::bounded);
        let before = thread_counts().1;
        state.set_text(&text);
        let loaded = thread_counts().1;
        assert!(loaded - before < text.len() as u64 + 16 * 1024);
        let at = text.len() / 2;
        state.select(at, at);
        state.insert(&note);
        let bytes = thread_counts().1 - loaded;
        assert_eq!(&state.text()[at..at + note.len()], note);
        assert!(bytes < 16 * 1024, "first edit requested {bytes} bytes");
    }
}

#[test]
fn a_steady_focused_frame_allocates_nothing() {
    let mut f = Field::new();
    warm(&mut f);
    for round in 0..20 {
        f.rig.send(Event::Visibility(true));
        let (n, drawn) = allocations(|| f.rig.frame());
        assert!(drawn);
        assert_eq!(n, 0, "round {round}: a steady frame allocated");
    }
}

#[test]
fn a_focused_field_draining_no_images_allocates_nothing() {
    let mut state = ev_ui::TextFieldState::default();
    let mut rig = common::Rig::new(300.0, 100.0, 1.0, move |ui| {
        ui.focus(FIELD);
        ui.text_field(FIELD, &mut state, "", &style());
        ui.accept_pasted_image(FIELD);
        assert_eq!(ui.drain_pasted_images_for(FIELD).count(), 0);
    });
    for round in 0..40 {
        rig.send(Event::Visibility(true));
        let (n, drawn) = allocations(|| rig.frame());
        assert!(drawn);
        if round >= 20 {
            assert_eq!(n, 0, "round {round}");
        }
    }
}

#[test]
fn a_steady_frame_with_the_caret_off_allocates_nothing() {
    let mut f = Field::new();
    warm(&mut f);
    f.rig.script.advance(std::time::Duration::from_millis(520));
    for _ in 0..5 {
        f.rig.send(Event::Visibility(true));
        let (n, _) = allocations(|| f.rig.frame());
        assert_eq!(n, 0);
    }
    assert!(
        f.drawn.borrow().caret.is_empty(),
        "the caret was in its off half"
    );
}

#[test]
fn moving_the_caret_allocates_only_the_text_input() {
    let mut f = Field::new();
    warm(&mut f);
    let mut most = 0;
    for i in 0..20 {
        let key = if i % 2 == 0 { Key::Right } else { Key::Left };
        f.rig.send(key_down_with(key, NONE));
        let (n, drawn) = allocations(|| f.rig.frame());
        assert!(drawn);
        most = most.max(n);
    }
    // the description, and the driver's copy of it
    assert!(most <= 2, "a caret move allocated {most} times");
}

#[test]
fn extending_the_selection_allocates_only_the_text_input() {
    let mut f = Field::new();
    warm(&mut f);
    let mut most = 0;
    for i in 0..20 {
        let key = if i % 2 == 0 { Key::Down } else { Key::Up };
        f.rig.send(key_down_with(key, SHIFT));
        let (n, _) = allocations(|| f.rig.frame());
        most = most.max(n);
    }
    assert!(most <= 2, "{most}");
}

#[test]
fn plain_commits_cost_no_more_than_typing_the_same_key() {
    let mut input = Field::new();
    let mut keys = Field::new();
    warm(&mut input);
    warm(&mut keys);
    for _ in 0..20 {
        let mut key = key_down_with(Key::char('x'), NONE);
        if let Event::Key(k) = &mut key {
            k.text = Some("x".into());
        }
        keys.rig.send(key);
        input.rig.send(common::events::text_commit("x"));
        let (a, _) = allocations(|| keys.rig.frame());
        let (b, _) = allocations(|| input.rig.frame());
        assert_eq!(input.text(), keys.text());
        assert!(
            b <= a,
            "plain text allocated {b} times for {a} key allocations"
        );
    }
}

#[test]
fn a_steady_masked_frame_allocates_nothing() {
    let mut f = Field::new();
    f.state.borrow_mut().set_secret(true);
    warm(&mut f);
    for round in 0..20 {
        f.rig.send(Event::Visibility(true));
        let (n, drawn) = allocations(|| f.rig.frame());
        assert!(drawn);
        assert_eq!(n, 0, "round {round}: a steady masked frame allocated");
    }
    // the caret in its off half too
    f.rig.script.advance(std::time::Duration::from_millis(520));
    for _ in 0..5 {
        f.rig.send(Event::Visibility(true));
        let (n, _) = allocations(|| f.rig.frame());
        assert_eq!(n, 0);
    }
}

#[test]
fn scrolling_a_warm_long_paragraph_reuses_blocks_and_allocates_only_for_input() {
    for focused in [false, true] {
        let mut f = Field::new();
        if focused {
            f.focus();
        }
        f.set(&"word ".repeat(2048), 0, 0);
        for round in 0..64 {
            let dy = if round % 2 == 0 { -LINE } else { LINE };
            f.rig.send(common::events::scroll(30.0, 15.0, 0.0, dy));
            let (count, drawn) = allocations(|| f.rig.frame());
            assert!(drawn);
            if round >= 32 {
                // a focused caret moves in window coordinates. only the
                // host's new TextInput and the driver's copy can allocate.
                assert!(count <= if focused { 2 } else { 0 }, "{count} allocations");
                assert_eq!(f.rig.stats().layers_rebuilt, 0);
            }
        }
    }
}

#[test]
fn fractional_horizontal_scroll_reuses_the_fragment_buffers() {
    for (len, offset) in [(65_536, 34_500.0), (1_048_576, 6_289_955.0)] {
        let mut f = Field::with(single_style(), 1.5, false);
        f.set(&"a".repeat(len), 0, 0);
        f.send(common::events::scroll(30.0, 12.0, -offset, 0.0));
        for round in 0..32 {
            let dx = if round % 2 == 0 { -1.0 } else { 1.0 };
            f.rig.send(common::events::scroll(30.0, 12.0, dx, 0.0));
            let (count, drawn) = allocations(|| f.rig.frame());
            assert!(drawn);
            if round >= 16 {
                assert_eq!(count, 0, "round {round}");
                assert!(f.rig.stats().render.instances < 1024);
            }
        }
    }
}

#[test]
fn a_warm_tall_selection_with_marks_allocates_nothing() {
    let mut style = style();
    style.max_lines = 2048;
    let selection = style.selection;
    let mut f = Field::with(style, 1.0, false);
    let text = "a".repeat(65_536);
    f.state
        .borrow_mut()
        .set_marks(&[(0..text.len(), selection)], 3.0);
    f.set(&text, 0, text.len());
    for round in 0..32 {
        f.rig.send(Event::Visibility(true));
        let (count, drawn) = allocations(|| f.rig.frame());
        assert!(drawn);
        if round >= 16 {
            assert_eq!(count, 0, "round {round}");
        }
    }
}

#[test]
fn painting_a_selection_and_marks_skips_hanging_spaces() {
    fn instructions(spaces: usize, marked: bool) -> u64 {
        // eleven rows defer the overlays until paint. the last row holds
        // 32 letters and the entire tail, even beyond the right clip.
        let mut f = Field::new();
        let text = "x".repeat(512) + &" ".repeat(spaces);
        if marked {
            f.state
                .borrow_mut()
                .set_marks(&[(0..text.len(), style().selection)], 3.0);
        }
        f.set(&text, 0, text.len());
        assert_eq!(f.state.borrow().scroll_offset(), 7.0 * LINE);
        for _ in 0..4 {
            f.send(Event::Visibility(true));
        }
        f.rig.send(Event::Visibility(true));
        let (drawn, sample) = ev_gauge::measure(|| f.rig.frame());
        assert!(drawn);
        assert_eq!(sample.allocs, 0);
        let rows = &f.drawn.borrow().selection;
        let width = (32 + spaces) as f32 * CHAR;
        assert!(rows.contains(&[PAD, PAD + 3.0 * LINE, width, LINE]));
        assert_eq!(rows.iter().any(|r| r[3] < LINE && r[2] > width), marked);
        sample.instructions
    }

    for marked in [false, true] {
        let short = instructions(4096, marked);
        let long = instructions(1 << 20, marked);
        if short != 0 && long != 0 {
            assert!(long < short * 4, "{short} vs {long} instructions");
        }
    }
}

#[test]
fn refusing_text_over_the_byte_limit_copies_none_of_it() {
    // every other byte goes away, so the length alone does not decide
    let text = "\r\n".repeat(4 * 1024);
    let mut state = ev_ui::TextFieldState::bounded(4 * 1024 + 2);
    for kept in ["", "ab", "abcd"] {
        state.set_text(kept);
        state.select(kept.len(), kept.len());
        let before = thread_counts().1;
        state.insert(&text);
        let copied = thread_counts().1 - before;
        let fits = kept.len() < 4;
        assert_eq!(state.take_limit_hit(), !fits);
        assert_eq!(copied == 0, !fits, "{copied} bytes");
        assert_eq!(state.text().len(), if fits { kept.len() + 4096 } else { 4 });
    }
    // far too much text of any kind, and one byte too many
    state.set_text("");
    for text in [text.repeat(8), "a".repeat(4099), "a\r\n".repeat(2050)] {
        let before = thread_counts().1;
        state.insert(&text);
        assert_eq!(thread_counts().1, before);
        assert!(state.take_limit_hit());
        assert_eq!(state.text(), "");
    }
}
