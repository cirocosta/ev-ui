// Exercise the actual AppKit selectors on a detached view between individual
// scripted frames. The large untouched prefix keeps wrapping during input.
use super::*;

fn frame(view: &Detached, s: &mut Rig, w: WindowId, owner: Id, phase: &str) {
    assert!(s.frame(w));
    let host = s.window(w).unwrap();
    let input = host.text_input().expect("focused field");
    let wraps = s.handler().stats().texts_wrapped;
    let queued = host.frame_requested();
    println!(
        "pending resize | {phase} | wrapped {wraps} | next frame {queued} | host mark {:?} | rect {:?}",
        host.marked_range(),
        input.rect
    );
    assert!(
        (1..512).contains(&wraps),
        "expected bounded work during {phase}"
    );
    assert!(queued, "resize must still be pending during {phase}");
    assert!(input.text.len() <= 4096);
    assert!(input.rect.x >= 0.0 && input.rect.x < 360.0, "{phase}");
    assert!(input.rect.y >= 0.0 && input.rect.y < SIZE.1, "{phase}");
    assert!(input.rect.width > 0.0 && input.rect.height > 0.0);
    view.publish(input.clone(), host.marked_range(), host.composition_ends());
    assert_eq!(s.handler().focused_node_id(), Some(Id::within(PAGE, owner)));
    assert_eq!(s.handler().app().leaks, 0);
}

fn verify(s: &Rig, prefix: &str, tail: &str, mark: Option<&str>, undos: usize, note: &str) {
    let app = s.handler().app();
    let (before, after) = app.draft.text().split_at(prefix.len());
    assert!(before == prefix, "changed prefix");
    assert_eq!(after, tail);
    let bytes = mark.map(|m| {
        let lo = prefix.len() + tail.find(m).unwrap();
        (lo, lo + m.len())
    });
    assert_eq!(app.draft.composition(), bytes);
    assert_eq!(app.draft.undo_steps(), undos);
    assert_eq!(app.note.text(), note);
    assert_eq!(app.note.composition(), None);
    println!(
        "verified | prefix unchanged {} B | A {tail:?} | A mark {bytes:?} | undo steps {undos} | B {note:?}",
        prefix.len()
    );
}

pub fn run(explicit: bool) {
    println!("pending resize | explicit ranges {explicit}");
    let prefix = "abcdefghijklmnopqrstuvwxyz0123456789\n".repeat(4096) + "𠮷田さんと東京から";
    let original = format!("{prefix}大阪へ。");
    let at = prefix.len();
    let view = Detached::new();
    let (mut s, w) = fixture(&original, (at, at + "大阪".len()));
    publish(&view, &mut s, w);
    let range = |s: &Rig| explicit.then(|| named(s, w, "大阪"));
    let live = || explicit.then(|| view.marked().unwrap());
    s.send(w, view.compose("お", range(&s)));
    publish(&view, &mut s, w);
    verify(&s, &prefix, "おへ。", Some("お"), 0, "");
    s.send(
        w,
        Event::Resized {
            size: (360., SIZE.1),
            scale: 2.,
        },
    );
    frame(&view, &mut s, w, A, "first resize with accepted mark");
    assert_eq!(view.marked(), Some(named(&s, w, "お")));
    s.send(w, view.compose("おお", live()));
    s.send(w, view.compose("おおさか", live()));
    s.send(w, view.insert("大坂", live()));
    frame(&view, &mut s, w, A, "callback burst with commit");
    verify(&s, &prefix, "大坂へ。", None, 1, "");
    s.send(w, key(Key::char('z'), Modifiers::META));
    frame(&view, &mut s, w, A, "undo committed burst");
    verify(&s, &prefix, "大阪へ。", None, 0, "");
    assert_eq!(s.handler().app().draft.selection(), (at, at + "大阪".len()));

    s.send(w, view.compose("おお", range(&s)));
    frame(&view, &mut s, w, A, "second mark");
    verify(&s, &prefix, "おおへ。", Some("おお"), 0, "");
    let ends = s.window(w).unwrap().composition_ends();
    s.send(w, view.compose("おおさか", live()));
    s.send(w, key(Key::Tab, Modifiers::NONE));
    s.send(w, view.insert("大阪市", live()));
    frame(&view, &mut s, w, B, "stale terminal after transfer");
    verify(&s, &prefix, "おおへ。", None, 1, "");
    assert_eq!(s.window(w).unwrap().composition_ends(), ends + 1);
    assert_eq!(s.handler().app().note.undo_steps(), 0);
    assert_eq!(view.marked(), None);
    s.send(w, view.insert("確認済み", None));
    frame(&view, &mut s, w, B, "fresh edit in B");
    verify(&s, &prefix, "おおへ。", None, 1, "確認済み");
    assert_eq!(s.handler().app().note.undo_steps(), 1);
    s.send(w, key(Key::Tab, Modifiers::SHIFT));
    frame(&view, &mut s, w, A, "return to A");
    s.send(w, key(Key::char('z'), Modifiers::META));
    frame(&view, &mut s, w, A, "undo interrupted mark");
    verify(&s, &prefix, "大阪へ。", None, 0, "確認済み");
    s.send(w, view.insert("京都", range(&s)));
    frame(&view, &mut s, w, A, "fresh edit after undo");
    verify(&s, &prefix, "京都へ。", None, 1, "確認済み");
    publish(&view, &mut s, w);
    verify(&s, &prefix, "京都へ。", None, 1, "確認済み");
    assert!(!s.window(w).unwrap().frame_requested());
    println!("pending resize | explicit ranges {explicit} | settled without a wrong-field commit");
}
