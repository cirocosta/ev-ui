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
