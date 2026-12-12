//! Cached logical input claims coexist with the underlay's visual suppression.

use ev_draw::geom::Rect;
use ev_host::{Host, Key, TextInput};
use ev_ui::Id;

use crate::common::events;
use crate::logical_flow_support::*;

struct Owner {
    input: TextInput,
    ends: u32,
    secure: (u32, u32),
}

fn suppressed() -> (Window, Owner) {
    let mut w = Window::new(16_777_216.5, 2.0);
    let app = w.script.handler_mut().app_mut();
    app.input.set_secret(true);
    app.wants_tabs = true;
    w.frame();
    w.focus();
    w.send(events::compose("marked", (6, 6), None));
    w.script.handler_mut().app_mut().cache = true;
    w.frame();
    assert!(w.script.handler().app().drawn_caret.is_some());
    let window = w.script.window(w.id).unwrap();
    let secure = w.script.host().secure_input();
    let owner = Owner {
        input: window.text_input().unwrap().clone(),
        ends: window.composition_ends(),
        secure: (secure.enables(), secure.disables()),
    };
    let app = w.script.handler_mut().app_mut();
    app.suppress_field = true;
    app.cache_key += 1;
    w.frame();
    assert_eq!(
        w.script.handler().stats().nodes_cached,
        0,
        "first use the uncached suppression path"
    );
    assert!(w.script.handler().app().drawn_caret.is_none());
    assert!(
        !w.script.host().timers().is_empty(),
        "the previously armed timer is still pending"
    );
    (w, owner)
}

fn assert_owner(w: &Window, owner: &Owner) {
    let app = w.script.handler().app();
    assert_eq!(
        app.focused,
        Some(Id::within(Id::within(PAGE, MIDDLE), FIELD))
    );
    assert_eq!(app.input.text(), "marked");
    assert_eq!(app.input.selection(), (6, 6));
    assert_eq!(app.input.composition(), Some((0, 6)));
    let window = w.script.window(w.id).unwrap();
    assert_eq!(window.text_input(), Some(&owner.input));
    assert_eq!(window.composition_ends(), owner.ends);
    let secure = w.script.host().secure_input();
    assert!(secure.active());
    assert_eq!((secure.enables(), secure.disables()), owner.secure);
}

fn fire_next_timer(w: &mut Window) {
    let (at, _) = w
        .script
        .host()
        .timers()
        .first()
        .copied()
        .expect("one pending blink deadline");
    w.script.advance(at.since(w.script.host().now()));
    assert!(w.script.frame(w.id));
}

#[test]
fn copied_suppressed_logical_field_keeps_ime_secure_and_tab_owner_without_caret() {
    let (mut w, owner) = suppressed();
    for _ in 0..2 {
        w.frame();
        assert!(w.script.handler().stats().nodes_cached > 0);
        assert_owner(&w, &owner);
        assert!(
            w.script.handler().app().drawn_caret.is_none(),
            "a copied underlay must not reactivate its caret"
        );
    }
    w.send(events::key_down(Key::Tab));
    assert_owner(&w, &owner);
    assert!(w.script.handler().app().drawn_caret.is_none());
    // the queued key was discarded, not routed as focus navigation
    w.script.handler_mut().app_mut().suppress_field = false;
    w.frame();
    assert!(w.script.handler().stats().nodes_cached > 0);
    assert_owner(&w, &owner);
    assert!(w.script.handler().app().drawn_caret.is_some());
}

#[test]
fn suppressed_copies_do_not_rearm_blink_and_unsuppressed_copy_resumes_it() {
    let (mut w, owner) = suppressed();
    for _ in 0..2 {
        w.frame();
        assert!(w.script.handler().stats().nodes_cached > 0);
        assert_owner(&w, &owner);
    }
    // suppression does not cancel the timer the active field armed earlier
    fire_next_timer(&mut w);
    assert!(w.script.handler().stats().nodes_cached > 0);
    assert_owner(&w, &owner);
    assert!(w.script.handler().app().drawn_caret.is_none());
    assert!(
        w.script.host().timers().is_empty(),
        "suppressed copies must not schedule another blink"
    );
    w.script.advance(std::time::Duration::from_secs(2));
    assert!(
        !w.script.frame(w.id),
        "there is no recurring underlay blink frame"
    );
    w.script.handler_mut().app_mut().suppress_field = false;
    w.frame();
    assert!(w.script.handler().stats().nodes_cached > 0);
    assert_owner(&w, &owner);
    assert!(
        !w.script.host().timers().is_empty(),
        "an unsuppressed copy resumes its caret deadline"
    );
    fire_next_timer(&mut w);
    assert!(w.script.handler().stats().nodes_cached > 0);
    assert_owner(&w, &owner);
    let rect = w.script.window(w.id).unwrap().text_input().unwrap().rect;
    assert_eq!(
        w.script.handler().app().drawn_caret,
        Some(Rect::new(rect.x, rect.y, rect.width, rect.height))
    );
    assert!(!w.script.frame(w.id));
}

#[test]
fn presentation_hidden_cached_claims_keep_native_input_without_rearming_the_caret() {
    for (outer, inner) in [(false, true), (true, false)] {
        let mut w = Window::new(16_777_216.5, 2.0);
        let app = w.script.handler_mut().app_mut();
        app.input.set_secret(true);
        app.wants_tabs = true;
        w.frame();
        w.focus();
        w.send(events::compose("marked", (6, 6), None));
        w.script.handler_mut().app_mut().cache = true;
        w.frame();
        let input = w.script.window(w.id).unwrap().text_input().unwrap().clone();
        let secure = w.script.host().secure_input();
        let owner = Owner {
            input,
            ends: w.script.window(w.id).unwrap().composition_ends(),
            secure: (secure.enables(), secure.disables()),
        };
        let retry = w.script.host().now() + std::time::Duration::from_secs(3);
        let app = w.script.handler_mut().app_mut();
        app.presentation_retry = Some(retry);
        app.cache_presentation = outer;
        app.claim_presentation = inner;
        if !inner {
            app.cache_key += 1;
        }
        w.frame();
        assert_owner(&w, &owner);
        assert!(w.script.handler().app().drawn_caret.is_none());
        assert_eq!(
            w.script.handler().stats().nodes_cached,
            0,
            "entry mode invalidates once"
        );
        w.frame();
        assert!(w.script.handler().stats().nodes_cached > 0);
        assert_owner(&w, &owner);
        assert!(w.script.handler().app().drawn_caret.is_none());
        fire_next_timer(&mut w);
        assert_eq!(
            w.script.host().timers().len(),
            1,
            "only the explicit retry stays armed"
        );
        assert_eq!(w.script.host().timers()[0].0, retry);
        w.script.advance(std::time::Duration::from_secs(2));
        assert!(!w.script.frame(w.id));
        w.script.advance(retry.since(w.script.host().now()));
        assert!(
            w.script.frame(w.id),
            "hidden presentation preserves application retry deadlines"
        );
        assert_eq!(w.script.host().timers(), [] as [(ev_host::Time, u64); 0]);
        w.send(events::compose("updated", (2, 5), None));
        assert_eq!(w.script.handler().app().input.selection(), (2, 5));
        assert_eq!(
            w.script.window(w.id).unwrap().composition_ends(),
            owner.ends
        );
        w.send(events::text_commit("updated"));
        w.send(events::key_down(Key::Tab));
        assert_eq!(w.script.handler().app().input.text(), "updated\t");
        assert_eq!(
            w.script.handler().app().focused,
            Some(Id::within(Id::within(PAGE, MIDDLE), FIELD))
        );
        assert_eq!(
            w.script.window(w.id).unwrap().composition_ends(),
            owner.ends
        );
        assert!(w.script.host().secure_input().active());
        let app = w.script.handler_mut().app_mut();
        app.cache_presentation = true;
        app.claim_presentation = true;
        if !inner {
            app.cache_key += 1;
        }
        w.frame();
        assert!(w.script.handler().app().drawn_caret.is_some());
        assert_ne!(w.script.host().timers(), [] as [(ev_host::Time, u64); 0]);
        assert_eq!(
            w.script.window(w.id).unwrap().text_input().unwrap().text,
            "\u{2022}".repeat(8)
        );
    }
}

#[test]
fn a_hidden_presentation_scope_keeps_a_focused_sibling_visible_and_editable() {
    let mut w = Window::new(16_777_216.5, 2.0);
    w.focus();
    let app = w.script.handler_mut().app_mut();
    app.cache = true;
    app.cache_presentation = false;
    w.frame();
    let other = Id::within(Id::within(PAGE, MIDDLE), OTHER);
    let rect = w.script.handler().geometry().rect(other).unwrap();
    w.send(events::pointer_down(rect.x + 8.0, rect.y + 4.0));
    w.send(events::pointer_up(rect.x + 8.0, rect.y + 4.0));
    w.send(events::text_commit("outside"));
    assert_eq!(w.script.handler().app().other.text(), "outside");
    assert_eq!(w.script.handler().app().focused, Some(other));
    assert!(w.script.handler().app().drawn_caret.is_some());
    assert_ne!(w.script.host().timers(), [] as [(ev_host::Time, u64); 0]);
    assert_eq!(
        w.script.window(w.id).unwrap().text_input().unwrap().text,
        "outside"
    );
}
