use std::thread;

use super::*;
use crate::event::{Pointer, PointerKind};
use crate::keys::Modifiers;
use crate::types::Rect;
use crate::{Key, KeyEvent, KeyState};

type Hook = fn(&mut Rec, &mut dyn Host, WindowId, &Event);

/// Records what it saw; `hook` lets one test script the handler's reaction.
#[derive(Default)]
struct Rec {
    log: Vec<String>,
    hook: Option<Hook>,
    windows: Vec<WindowId>,
}

impl Handler for Rec {
    fn start(&mut self, host: &mut dyn Host) {
        self.log.push("start".into());
        let id = host.open_window(WindowOptions {
            title: "one".into(),
            ..Default::default()
        });
        self.windows.push(id);
        // events caused by open_window must not arrive inside start.
        self.log.push("start-end".into());
    }

    fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event) {
        self.log
            .push(format!("event {} {}", window.0, label(&event)));
        if let Some(hook) = self.hook {
            hook(self, host, window, &event);
        }
        self.log.push("event-end".into());
    }

    fn wake(&mut self, _: &mut dyn Host) {
        self.log.push("wake".into());
    }

    fn command(&mut self, host: &mut dyn Host, command: Command) {
        self.log
            .push(format!("command {command:?} at {}", host.now().as_nanos()));
        if command == Command::Menu(99) {
            host.activate();
        }
        if command == Command::Timer(1) {
            // a timer that schedules another one, in the past.
            host.set_timer(Time::from_nanos(0), 9);
        }
    }
}

fn label(event: &Event) -> &'static str {
    match event {
        Event::Frame(_) => "frame",
        Event::Resized { .. } => "resized",
        Event::Pointer(_) => "pointer",
        Event::Focus(_) => "focus",
        Event::Magnify(_) => "magnify",
        _ => "other",
    }
}

fn first(script: &Script<Rec>) -> WindowId {
    script.windows()[0]
}

fn at(nanos: u64) -> Time {
    Time::from_nanos(nanos)
}

#[test]
fn start_opens_a_window_and_its_resize_follows_the_callback() {
    let script = Script::new(Rec::default());
    let log = &script.handler().log;
    assert_eq!(log[..2], ["start", "start-end"]);
    assert_eq!(log[2], "event 1 resized");
    let window = script.window(first(&script)).expect("window exists");
    assert_eq!(window.title(), "one");
    assert_eq!(window.size(), (800.0, 600.0));
    assert!(window.is_focused() && window.is_visible());
}

#[test]
fn frame_arrives_only_on_request_and_advances_the_clock() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    // the first `Resized` asked for a frame, as on the real host.
    assert!(script.window(id).expect("open").frame_requested());
    assert!(script.frame(id));
    assert!(!script.frame(id));
    assert_eq!(script.frames_delivered(id), 1);

    script.host_mut().window(id).expect("open").request_frame();
    script.host_mut().window(id).expect("open").request_frame();
    // the clock was idle, so the frame is immediate and time stands still.
    assert!(script.frame(id));
    assert_eq!(script.host().now(), at(0));
    // idempotent requests give one frame.
    assert!(!script.frame(id));
    assert_eq!(script.frames_delivered(id), 2);

    // while frames keep being requested, each one is a refresh later.
    script.handler_mut().hook = Some(|_, host, window, event| {
        if let Event::Frame(_) = event {
            host.window(window).expect("open").request_frame();
        }
    });
    script.host_mut().window(id).expect("open").request_frame();
    assert!(script.frame(id));
    assert_eq!(script.host().now(), at(0));
    assert!(script.frame(id));
    assert_eq!(script.host().now(), at(8_333_333));
}

#[test]
fn a_clock_request_coalesces_and_falls_back_for_a_hidden_window() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    // leave the immediate frame from open_window alone.
    script.host_mut().window(id).unwrap().request_clock_frame();
    assert!(script.frame(id));
    assert_eq!(script.host().now(), at(0));

    let window = script.host_mut().window(id).unwrap();
    window.request_clock_frame();
    window.request_clock_frame();
    assert!(script.frame(id));
    assert_eq!(script.host().now(), at(DEFAULT_INTERVAL));
    assert!(!script.frame(id));

    script.send(id, Event::Visibility(false));
    script.host_mut().window(id).unwrap().request_clock_frame();
    assert!(script.frame(id));
    assert_eq!(script.host().now(), at(DEFAULT_INTERVAL));
    assert!(!script.frame(id));
}

#[test]
fn requests_inside_a_frame_belong_to_the_next_callback() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.handler_mut().hook = Some(|rec, host, window, event| {
        if let Event::Frame(_) = event {
            let w = host.window(window).unwrap();
            let joined = w.frame_requests_coalesced().unwrap();
            rec.log.push(format!("coalesced {joined}"));
            if joined {
                w.request_frame();
                assert_eq!(w.frame_requests_coalesced(), Some(true));
            }
        }
    });
    // the first clock request joins the initial resize. then reverse
    // the order and join a clock request with an ordinary one.
    for initial in [true, false] {
        let w = script.host_mut().window(id).unwrap();
        w.request_clock_frame();
        if !initial {
            w.request_frame();
        }
        assert!(script.frame(id));
        assert_eq!(script.window(id).unwrap().frame_requests_coalesced(), None);
        assert!(script.frame(id));
        assert!(!script.frame(id));
    }
    let joined: Vec<_> = script
        .handler()
        .log
        .iter()
        .filter_map(|entry| entry.strip_prefix("coalesced "))
        .collect();
    assert_eq!(joined, ["true", "false", "true", "false"]);
}

#[test]
fn frame_times_follow_the_virtual_clock() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.set_refresh_interval(Duration::from_millis(10));
    script.handler_mut().hook = Some(|rec, host, window, event| {
        if let Event::Frame(f) = event {
            assert_eq!(f.interval, 10_000_000);
            assert_eq!(f.target - f.now, Duration::from_millis(10));
            assert_eq!(f.now, host.now());
            rec.log.push(format!("{:?}", f.kind));
            host.window(window).expect("open").request_frame();
        }
    });
    for _ in 0..3 {
        assert!(script.frame(id));
    }
    // immediate first, then the clock runs: two refreshes passed.
    assert_eq!(script.host().now(), at(20_000_000));
    let kinds: Vec<&String> = script
        .handler()
        .log
        .iter()
        .filter(|l| matches!(l.as_str(), "Immediate" | "Clock"))
        .collect();
    assert_eq!(kinds, ["Immediate", "Clock", "Clock"]);
}

#[test]
fn the_clock_idles_when_the_handler_stops_asking() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.handler_mut().hook = Some(|rec, host, window, event| {
        if let Event::Frame(f) = event {
            rec.log.push(format!("{:?}", f.kind));
            if rec.log.iter().filter(|l| l.as_str() == "Clock").count() < 1 {
                host.window(window).expect("open").request_frame();
            }
        }
    });
    assert!(script.frame(id));
    // a request after the clock went idle is immediate again.
    script.host_mut().window(id).expect("open").request_frame();
    assert!(script.frame(id));
    let kinds: Vec<&String> = script
        .handler()
        .log
        .iter()
        .filter(|l| matches!(l.as_str(), "Immediate" | "Clock"))
        .collect();
    assert_eq!(kinds, ["Immediate", "Clock"]);
    assert!(!script.frame(id));
    script.host_mut().window(id).expect("open").request_frame();
    assert!(script.frame(id));
    assert_eq!(
        script
            .handler()
            .log
            .iter()
            .filter(|l| *l == "Immediate")
            .count(),
        2
    );
}

#[test]
fn timers_fire_in_order_at_their_own_time() {
    let mut script = Script::new(Rec::default());
    let host = script.host_mut();
    host.set_timer(at(300), 3);
    host.set_timer(at(100), 2);
    host.set_timer(at(100), 1);
    host.set_timer(at(900), 4);
    assert_eq!(
        host.timers(),
        [(at(100), 2), (at(100), 1), (at(300), 3), (at(900), 4)]
    );

    script.advance(Duration::from_nanos(500));
    let fired: Vec<&String> = script
        .handler()
        .log
        .iter()
        .filter(|l| l.starts_with("command"))
        .collect();
    assert_eq!(
        fired,
        [
            "command Timer(2) at 100",
            "command Timer(1) at 100",
            // the timer set in the past by token 1 fires right after it,
            // at the clock's current time.
            "command Timer(9) at 100",
            "command Timer(3) at 300",
        ]
    );
    assert_eq!(script.host().now(), at(500));
    assert_eq!(script.host().timers(), [(at(900), 4)]);
}

#[test]
fn set_timer_moves_and_cancel_removes() {
    let mut script = Script::new(Rec::default());
    let host = script.host_mut();
    host.set_timer(at(100), 5);
    host.set_timer(at(400), 5);
    host.set_timer(at(200), 6);
    host.cancel_timer(6);
    host.cancel_timer(77);
    assert_eq!(host.timers(), [(at(400), 5)]);
    script.advance(Duration::from_nanos(300));
    assert_eq!(script.host().timers().len(), 1);
    script.advance(Duration::from_nanos(100));
    assert_eq!(script.host().timers().len(), 0);
    assert!(
        script
            .handler()
            .log
            .iter()
            .any(|l| l == "command Timer(5) at 400")
    );
}

#[test]
fn a_clock_frame_fires_the_timers_due_before_it() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.handler_mut().hook = Some(|_, host, window, event| {
        if let Event::Frame(_) = event {
            host.window(window).expect("open").request_frame();
        }
    });
    script.host_mut().set_timer(at(1_000), 7);
    // the immediate frame leaves the clock alone; the clock frame moves it
    // past the timer.
    assert!(script.frame(id));
    assert!(script.frame(id));
    let log = &script.handler().log;
    let timer = log
        .iter()
        .position(|l| l == "command Timer(7) at 1000")
        .expect("timer fired");
    let frames: Vec<usize> = log
        .iter()
        .enumerate()
        .filter(|(_, l)| *l == "event 1 frame")
        .map(|(i, _)| i)
        .collect();
    assert!(frames[0] < timer && timer < frames[1]);
}

#[test]
fn wakes_coalesce() {
    let mut script = Script::new(Rec::default());
    assert!(!script.wake_pending());
    let waker = script.host().waker();
    waker.wake();
    waker.wake();
    waker.clone().wake();
    assert!(script.wake_pending());
    assert!(!script.wake_pending());
    waker.wake();
    assert!(script.wake_pending());
    let delivered = script.handler().log.iter().filter(|l| *l == "wake").count();
    assert_eq!(delivered, 2);
}

#[test]
fn wakes_coalesce_across_threads() {
    let mut script = Script::new(Rec::default());
    let waker = script.host().waker();
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let waker = waker.clone();
            thread::spawn(move || {
                for _ in 0..10_000 {
                    waker.wake();
                }
            })
        })
        .collect();
    for t in threads {
        t.join().expect("thread finished");
    }
    assert!(script.wake_pending());
    assert!(!script.wake_pending());
    assert_eq!(
        script.handler().log.iter().filter(|l| *l == "wake").count(),
        1
    );
}

#[test]
fn opening_a_window_during_an_event_defers_its_events() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.handler_mut().hook = Some(|rec, host, window, event| {
        if let (Event::Focus(true), WindowId(1)) = (event, window) {
            let id = host.open_window(WindowOptions {
                size: (300.0, 200.0),
                ..Default::default()
            });
            rec.windows.push(id);
            rec.log.push("opened".into());
        }
    });
    script.send(id, Event::Focus(true));
    let log = &script.handler().log;
    let opened = log.iter().position(|l| l == "opened").expect("opened");
    // the callback finishes, then the new window's resize arrives, then
    // the key window changes hands.
    assert_eq!(log[opened + 1], "event-end");
    assert_eq!(log[opened + 2], "event 2 resized");
    assert!(log.iter().any(|l| l == "event 1 focus"));
    assert!(log.iter().any(|l| l == "event 2 focus"));
    assert!(script.window(id).is_some_and(|w| !w.is_focused()));
    assert!(
        script
            .window(WindowId(2))
            .is_some_and(ScriptWindow::is_focused)
    );
    assert_eq!(script.windows().len(), 2);
    assert_eq!(
        script.window(WindowId(2)).expect("second").size(),
        (300.0, 200.0)
    );
}

#[test]
fn closing_a_window_drops_its_pending_events() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.handler_mut().hook = Some(|rec, host, _, event| {
        if let (Event::Focus(false), false) = (event, rec.log.iter().any(|l| l == "hooked")) {
            rec.log.push("hooked".into());
            let id = host.open_window(WindowOptions::default());
            host.close_window(id);
        }
    });
    script.send(id, Event::Focus(false));
    assert_eq!(script.windows(), [id]);
    assert!(!script.handler().log.iter().any(|l| l == "event 2 resized"));
    script.send(WindowId(2), Event::Focus(true));
    assert!(!script.handler().log.iter().any(|l| l == "event 2 focus"));
}

#[test]
fn send_updates_the_fake_window() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.send(
        id,
        Event::Resized {
            size: (10.0, 20.0),
            scale: 1.0,
        },
    );
    script.send(id, Event::Focus(false));
    script.send(id, Event::Visibility(false));
    let w = script.window(id).expect("open");
    assert_eq!((w.size(), w.scale()), ((10.0, 20.0), 1.0));
    assert!(!w.is_focused() && !w.is_visible());
    script.set_appearance(Appearance::Dark);
    assert_eq!(script.host().appearance(), Appearance::Dark);
    assert!(script.handler().log.iter().any(|l| l == "event 1 other"));
}

#[test]
fn clipboard_roundtrips() {
    let mut script = Script::new(Rec::default());
    assert_eq!(script.host_mut().clipboard_text(), None);
    script.host_mut().set_clipboard_text("héllo");
    assert_eq!(script.host_mut().clipboard_text().as_deref(), Some("héllo"));
    assert_eq!(script.host().clipboard.as_deref(), Some("héllo"));
}

#[test]
fn clipboard_image_is_what_the_test_set() {
    let mut script = Script::new(Rec::default());
    assert!(script.host_mut().clipboard_image().is_none());
    script.host_mut().clipboard_image = Some(vec![1, 2, 3]);
    let image = script.host_mut().clipboard_image().expect("an image");
    assert_eq!(image.to_vec(), vec![1, 2, 3]);
}

#[test]
fn window_state_is_observable() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    let input = TextInput {
        rect: Rect {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
        },
        text: "abc".into(),
        selection: (1, 2),
    };
    {
        let w = script.host_mut().window(id).expect("open");
        w.set_title("renamed");
        w.set_cursor(Cursor::IBeam);
        w.set_text_input(Some(input.clone()));
        w.start_drag();
        w.titlebar_double_click();
        w.set_traffic_lights((16.0, 16.0));
        w.set_appearance(Appearance::Dark);
        w.toggle_fullscreen();
    }
    let w = script.window(id).expect("open");
    assert_eq!(
        (w.double_clicks(), w.traffic_lights()),
        (1, Some((16.0, 16.0)))
    );
    assert_eq!(w.window_appearance(), Some(Appearance::Dark));
    assert_eq!((w.title(), w.cursor()), ("renamed", Cursor::IBeam));
    assert_eq!(w.text_input(), Some(&input));
    assert!(w.is_fullscreen());
    assert_eq!(w.drags_started(), 1);
    script
        .host_mut()
        .window(id)
        .expect("open")
        .set_text_input(None);
    assert_eq!(script.window(id).expect("open").text_input(), None);
    script
        .host_mut()
        .window(id)
        .expect("open")
        .end_composition();
    let w = script.window(id).expect("open");
    assert_eq!((w.text_input_updates(), w.composition_ends()), (2, 1));

    script.host_mut().window(id).expect("open").minimize();
    assert!(!script.window(id).expect("open").is_visible());
    assert!(script.window(id).expect("open").is_minimized());
}

#[test]
fn set_size_reports_resized_after_the_callback_and_requests_a_frame() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    while script.frame(id) {}
    script.handler_mut().log.clear();
    script
        .host_mut()
        .window(id)
        .expect("open")
        .set_size(640.0, 480.0);
    // the window has the size at once; the handler hears of it when the
    // next callback returns, as with any event the window causes
    assert_eq!(script.window(id).expect("open").size(), (640.0, 480.0));
    assert_eq!(script.handler().log.len(), 0);
    script.command(Command::Menu(0));
    assert!(
        script.handler().log.iter().any(|l| l.contains("resized")),
        "{:?}",
        script.handler().log
    );
    assert!(script.window(id).expect("open").frame_requested());
}

#[test]
fn the_window_downcasts_through_as_any() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    let w = script.host_mut().window(id).expect("open");
    assert!(w.as_any().downcast_mut::<ScriptWindow>().is_some());
}

#[test]
fn urls_menus_and_quit_are_recorded() {
    let mut script = Script::new(Rec::default());
    let host = script.host_mut();
    host.open_url("https://example.com");
    host.set_menus(&[Menu {
        title: "File".into(),
        items: vec![],
    }]);
    assert!(!host.quit_called);
    host.quit();
    assert_eq!(script.host().opened_urls, ["https://example.com"]);
    assert_eq!(script.host().menus.len(), 1);
    assert!(script.host().quit_called);
}

#[test]
fn a_menu_key_equivalent_runs_its_command_and_not_the_window() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.host_mut().set_menus(&[Menu {
        title: "File".into(),
        items: vec![crate::MenuItem::Item {
            title: "Close".into(),
            command: 7,
            shortcut: Some(crate::Shortcut {
                key: 'w',
                modifiers: Modifiers::META,
            }),
        }],
    }]);
    let press = |key: Key, modifiers| {
        let mut event = KeyEvent::new(KeyState::Down, key);
        event.modifiers = modifiers;
        Event::Key(event)
    };
    script.send(id, press(Key::char('w'), Modifiers::META));
    // a chord the menu does not hold, and the key with no Command
    script.send(
        id,
        press(Key::char('w'), Modifiers::META | Modifiers::SHIFT),
    );
    script.send(id, press(Key::char('w'), Modifiers::NONE));
    let log = &script.handler().log;
    assert_eq!(
        log.iter().filter(|l| l.contains("command Menu(7)")).count(),
        1
    );
    assert_eq!(
        log.iter().filter(|l| l.ends_with(" other")).count(),
        2,
        "{log:?}"
    );
}

/// Cmd-Q is the application menu's Quit: it asks the handler to quit, as
/// the Dock's Quit does, ahead of a handler item on the same key.
#[test]
fn cmd_q_asks_to_quit_before_any_menu_or_window() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    let press = |key: Key, modifiers| {
        let mut event = KeyEvent::new(KeyState::Down, key);
        event.modifiers = modifiers;
        Event::Key(event)
    };
    let counts = |script: &Script<Rec>| {
        let log = &script.handler().log;
        let count = |what: &str| log.iter().filter(|l| l.contains(what)).count();
        (
            count("command QuitRequested"),
            count("Menu(7)"),
            log.iter().filter(|l| l.ends_with(" other")).count(),
        )
    };
    // Even without an application menu declaration, the default Quit exists.
    script.send(id, press(Key::char('q'), Modifiers::META));
    assert_eq!(counts(&script), (1, 0, 0));
    script.host_mut().set_menus(&[Menu {
        title: "File".into(),
        items: vec![crate::MenuItem::Item {
            title: "Query".into(),
            command: 7,
            shortcut: Some(crate::Shortcut {
                key: 'q',
                modifiers: Modifiers::META,
            }),
        }],
    }]);
    script.send(id, press(Key::char('q'), Modifiers::META));
    script.send(
        id,
        press(Key::char('q'), Modifiers::META | Modifiers::SHIFT),
    );
    assert_eq!(counts(&script), (2, 0, 1));

    // Stage the change: the installed application menu still owns Cmd-Q.
    script.host_mut().set_quit_key(false);
    script.send(id, press(Key::char('q'), Modifiers::META));
    assert_eq!(counts(&script), (3, 0, 1));

    // Install the custom menu, then remove it so the window owns Cmd-Q.
    let menus = script.host().menus.clone();
    script.host_mut().set_menus(&menus);
    script.send(id, press(Key::char('q'), Modifiers::META));
    assert_eq!(counts(&script), (3, 1, 1));
    script.host_mut().set_menus(&[]);
    script.send(id, press(Key::char('q'), Modifiers::META));
    assert_eq!(counts(&script), (3, 1, 2));

    // Re-enabling is staged as well: only the next install takes the key.
    script.host_mut().set_quit_key(true);
    script.send(id, press(Key::char('q'), Modifiers::META));
    assert_eq!(counts(&script), (3, 1, 3));
    script.host_mut().set_menus(&[]);
    script.send(id, press(Key::char('q'), Modifiers::META));
    assert_eq!(counts(&script), (4, 1, 3));
}

#[test]
fn commands_and_pointer_events_reach_the_handler() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.command(Command::Menu(3));
    script.send(
        id,
        Event::Pointer(
            Pointer::new(PointerKind::Down, (1.0, 2.0))
                .with_clicks(1)
                .with_modifiers(Modifiers::NONE),
        ),
    );
    let log = &script.handler().log;
    assert!(log.iter().any(|l| l == "command Menu(3) at 0"));
    assert!(log.iter().any(|l| l == "event 1 pointer"));
}

#[test]
fn events_for_closed_windows_are_ignored() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.host_mut().close_window(id);
    let before = script.handler().log.len();
    script.send(id, Event::Focus(true));
    assert!(!script.frame(id));
    assert_eq!(script.handler().log.len(), before);
    assert_eq!(script.frames_delivered(id), 0);
}

#[test]
fn opening_and_closing_windows_moves_the_focus() {
    let mut script = Script::new(Rec::default());
    let one = first(&script);
    let two = script.host_mut().open_window(WindowOptions::default());
    // the callback is not running, so deliver by sending nothing: a
    // command drains the queue.
    script.command(Command::Reopen);
    let log = script.handler().log.clone();
    let pos = |needle: &str| log.iter().position(|l| l == needle).expect("logged");
    assert!(pos("event 2 resized") < pos("event 2 focus"));
    assert!(script.window(one).is_some_and(|w| !w.is_focused()));
    assert!(script.window(two).is_some_and(ScriptWindow::is_focused));

    script.host_mut().close_window(two);
    script.command(Command::Reopen);
    // the closed window gets nothing; the one left becomes key again.
    assert!(script.window(one).is_some_and(ScriptWindow::is_focused));
    let last = script
        .handler()
        .log
        .iter()
        .rposition(|l| l == "event 1 focus");
    assert!(last.is_some());
    let gained = script
        .handler()
        .log
        .iter()
        .filter(|l| *l == "event 2 focus")
        .count();
    assert_eq!(gained, 1);
}

#[test]
fn a_wake_sent_before_start_through_the_late_bound_waker_is_delivered() {
    let mut early = None;
    let mut script = Script::with_waker(|waker| {
        // before the handler exists, another thread already holds the waker
        let other = waker.clone();
        thread::spawn(move || other.wake()).join().expect("wake");
        early = Some(waker);
        Rec::default()
    });
    assert!(!script.handler().log.iter().any(|l| l == "wake"));
    assert!(script.wake_pending());
    assert!(script.handler().log.iter().any(|l| l == "wake"));
    // coalesced: nothing more is pending, and the same waker still works
    assert!(!script.wake_pending());
    early.expect("waker").wake();
    assert!(script.wake_pending());
}

#[test]
fn activate_counts_and_unminimizes_and_focuses_the_window() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.host_mut().window(id).expect("open").minimize();
    script.send(id, Event::Focus(false));
    assert!(script.window(id).expect("open").is_minimized());
    assert!(!script.window(id).expect("open").is_focused());
    assert_eq!(script.host().activations(), 0);
    let before = script.handler().log.len();

    script.command(Command::Menu(99));

    assert_eq!(script.host().activations(), 1);
    let w = script.window(id).expect("open");
    assert!(!w.is_minimized() && w.is_visible() && w.is_focused());
    // the handler hears about it after the callback that asked
    let log = &script.handler().log[before..];
    let command = log
        .iter()
        .position(|l| l.starts_with("command"))
        .expect("ran");
    let focus = log
        .iter()
        .position(|l| l == "event 1 focus")
        .expect("focus");
    assert!(command < focus);
}

#[test]
fn activate_keeps_one_key_window_among_several() {
    let mut script = Script::new(Rec::default());
    let one = first(&script);
    let two = script.host_mut().open_window(WindowOptions::default());
    script.command(Command::Reopen);
    // the new window is key; ask for the old one back
    script.send(two, Event::Focus(false));
    script.send(one, Event::Focus(true));
    script.command(Command::Menu(99));
    assert!(script.window(one).expect("open").is_focused());
    assert!(!script.window(two).expect("open").is_focused());
    assert_eq!(script.host().activations(), 1);
}

#[test]
fn hide_retains_the_window_and_balances_secure_input_across_reopen() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script
        .host_mut()
        .window(id)
        .expect("open")
        .set_secure_input(true);
    assert!(script.host().secure_input().active());
    script.host_mut().window(id).expect("open").hide();
    assert!(!script.host().secure_input().active());
    script.command(Command::Reopen);
    let window = script.window(id).expect("retained");
    assert!(!window.is_visible() && !window.is_focused());
    assert!(!script.host().quit_called);
    script.command(Command::Menu(99));
    let window = script.window(id).expect("retained");
    assert!(window.is_visible() && window.is_focused());
    assert!(script.host().secure_input().active());
    script.host_mut().close_window(id);
    assert!(!script.host().secure_input().active());
    assert_eq!(script.host().secure_input().enables(), 2);
    assert_eq!(script.host().secure_input().disables(), 2);
}

#[test]
fn closing_the_key_window_gives_secure_input_to_the_next_that_wants_it() {
    let mut script = Script::new(Rec::default());
    let one = first(&script);
    let host = script.host_mut();
    host.window(one).expect("open").set_secure_input(true);
    let two = host.open_window(WindowOptions::default());
    assert!(!host.secure_input().active());
    host.close_window(two);
    assert!(host.window(one).expect("open").is_focused());
    assert!(host.secure_input().active());
}

#[test]
fn closing_the_key_window_passes_over_windows_that_are_not_shown() {
    let mut script = Script::new(Rec::default());
    let one = first(&script);
    let host = script.host_mut();
    let hidden = host.open_window(WindowOptions::default());
    let docked = host.open_window(WindowOptions::default());
    for id in [hidden, docked] {
        host.window(id).expect("open").set_secure_input(true);
    }
    host.window(hidden).expect("open").hide();
    host.window(docked).expect("open").minimize();
    let key = host.open_window(WindowOptions::default());
    let balance = |host: &ScriptHost| {
        let secure = host.secure_input();
        assert!(!secure.active());
        assert_eq!(secure.enables(), secure.disables());
    };
    balance(host);
    host.close_window(key);
    assert!(host.window(one).expect("open").is_focused());
    balance(host);
    // with nothing left on screen no window is key
    host.close_window(one);
    for id in [hidden, docked] {
        assert!(!host.window(id).expect("open").is_focused());
    }
    balance(host);
}

#[test]
fn minimizing_and_full_screen_tell_the_handler() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    assert!(script.frame(id));
    let before = script.handler().log.len();
    script.host_mut().window(id).expect("open").minimize();
    script
        .host_mut()
        .window(id)
        .expect("open")
        .toggle_fullscreen();
    script.command(Command::Reopen);
    let new: Vec<&String> = script.handler().log[before..]
        .iter()
        .filter(|l| l.starts_with("event 1"))
        .collect();
    assert_eq!(new, ["event 1 other", "event 1 resized"]);
    let w = script.window(id).expect("open");
    assert!(!w.is_visible() && w.is_fullscreen());
    assert_eq!(w.size(), (1512.0, 982.0));
    // the resize asked for a frame.
    assert!(w.frame_requested());
    script
        .host_mut()
        .window(id)
        .expect("open")
        .toggle_fullscreen();
    script.command(Command::Reopen);
    assert_eq!(script.window(id).expect("open").size(), (800.0, 600.0));
}

#[test]
fn a_resized_event_requests_a_frame() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    assert!(script.frame(id));
    assert!(!script.window(id).expect("open").frame_requested());
    script.send(
        id,
        Event::Resized {
            size: (10.0, 10.0),
            scale: 1.0,
        },
    );
    assert!(script.window(id).expect("open").frame_requested());
}

#[test]
fn resize_delivers_resized_then_a_resize_frame_in_one_turn() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    script.handler_mut().hook = Some(|rec, _, _, event| {
        if let Event::Frame(f) = event {
            rec.log.push(format!("kind {:?}", f.kind));
        }
    });
    let now = script.host().now();
    let before = script.handler().log.len();
    assert!(script.resize(id, (300.0, 200.0), 1.0));
    let new: Vec<&str> = script.handler().log[before..]
        .iter()
        .map(String::as_str)
        .filter(|l| l.starts_with("event 1 resized") || l.starts_with("kind"))
        .collect();
    assert_eq!(new, ["event 1 resized", "kind Resize"]);
    assert_eq!(script.host().now(), now);
    let w = script.window(id).expect("open");
    assert_eq!((w.size(), w.scale()), ((300.0, 200.0), 1.0));
    assert!(!w.frame_requested());
    script.host_mut().close_window(id);
    assert!(!script.resize(id, (1.0, 1.0), 1.0));
}

#[test]
fn sync_and_lead_are_recorded() {
    let mut script = Script::new(Rec::default());
    let id = first(&script);
    assert!(script.window(id).expect("open").display_sync());
    assert_eq!(script.window(id).expect("open").frame_lead(), None);
    let w = script.host_mut().window(id).expect("open");
    w.set_display_sync(false);
    w.set_frame_lead(Some(Duration::from_millis(3)));
    let w = script.window(id).expect("open");
    assert!(!w.display_sync());
    assert_eq!(w.frame_lead(), Some(Duration::from_millis(3)));
    let two = script.host_mut().open_window(WindowOptions {
        frame_lead: Some(Duration::from_millis(2)),
        ..WindowOptions::default()
    });
    assert_eq!(
        script.window(two).expect("open").frame_lead(),
        Some(Duration::from_millis(2))
    );
}

#[test]
fn a_pinch_reaches_the_handler_with_its_amount_and_the_pointer() {
    fn keep(rec: &mut Rec, _: &mut dyn Host, _: WindowId, event: &Event) {
        if let Event::Magnify(m) = event {
            rec.log.push(format!(
                "pinch {} at {:?} {:?} t={}",
                m.amount,
                m.position,
                m.phase,
                m.time.as_nanos()
            ));
        }
    }
    let mut script = Script::new(Rec {
        hook: Some(keep),
        ..Rec::default()
    });
    let id = first(&script);
    let mut pinch = crate::Magnify::new(0.25, (120.0, 40.0));
    pinch.time = at(7);
    assert_eq!(Event::Magnify(pinch).time(), Some(at(7)));
    script.send(id, Event::Magnify(pinch));
    let log = &script.handler().log;
    let n = log.len();
    assert_eq!(
        log[n - 3..],
        [
            "event 1 magnify".to_owned(),
            "pinch 0.25 at (120.0, 40.0) Changed t=7".to_owned(),
            "event-end".to_owned(),
        ]
    );
}

#[test]
fn externally_clocked_frame_and_wake_do_not_create_extra_ticks() {
    use std::sync::atomic::AtomicUsize;
    let calls = Arc::new(AtomicUsize::new(0));
    let signal = {
        let calls = Arc::clone(&calls);
        Arc::new(move || {
            calls.fetch_add(1, Ordering::Relaxed);
        })
    };
    let mut script = Script::with_wake_signal(signal, |_| Rec::default());
    let wake = script.host().waker();
    let id = first(&script);
    thread::spawn(move || {
        for _ in 0..20 {
            wake.wake();
        }
    })
    .join()
    .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(script.wake_pending());
    assert!(!script.wake_pending());
    script.host_mut().set_timer(at(200), 7);
    assert_eq!(script.next_timer_delay(), Some(Duration::from_nanos(200)));
    script.advance(Duration::from_nanos(50));
    assert_eq!(script.next_timer_delay(), Some(Duration::from_nanos(150)));
    assert!(script.frame_now(id));
    assert!(!script.frame_now(id));
    assert_eq!(script.host().now(), at(50));
    script.advance(Duration::from_nanos(150));
    assert_eq!(script.next_timer_delay(), None);
}

#[test]
fn each_host_clipboard_write_has_an_edge_even_if_text_is_identical() {
    let mut script = Script::new(Rec::default());
    let host = script.host_mut();
    assert_eq!(host.clipboard_writes(), 0);
    host.set_clipboard_text("é");
    assert_eq!(host.clipboard_writes(), 1);
    assert_eq!(host.clipboard_text().as_deref(), Some("é"));
    host.set_clipboard_text("é");
    assert_eq!(host.clipboard_writes(), 2);
}

#[test]
fn activation_targets_the_requested_window() {
    let mut script = Script::new(Rec::default());
    let first = script.windows()[0];
    let second = script.host_mut().open_window(WindowOptions::default());
    script.host_mut().activate_window(first);
    assert!(script.window(first).unwrap().is_focused());
    assert!(!script.window(second).unwrap().is_focused());
    script.host_mut().activate_window(second);
    assert!(!script.window(first).unwrap().is_focused());
    assert!(script.window(second).unwrap().is_focused());
}
