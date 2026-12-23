//! The run loop and the single door into the handler.
//!
//! Contract: everything that reaches the handler goes through [`post`].
//! When no callback is running, the item runs at once. When one is (so
//! `AppKit` called back from inside a host call), the item waits in a
//! queue and runs after the current callback returns, in order. Nothing
//! runs before `Handler::start`; what arrives earlier waits for it. Callers
//! of `post` must not hold a borrow of the handler or the host.
//!
//! Quit: `applicationShouldTerminate:` answers "later" and the host
//! replies once the handler has decided, so that a logout is cancelled
//! only when the handler really refuses.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSEvent, NSEventModifierFlags, NSEventType, NSMenuItem,
    NSModalPanelRunLoopMode,
};
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext, kCFRunLoopDefaultMode,
};
use objc2_foundation::{NSArray, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSURL};

use super::guard::{die, guard, guard_or, try_appkit};
use super::host::MacHost;
use super::inbox::Inbox;
use super::input;
use super::menu;
use super::wake;
use super::window::WindowShared;
use crate::{Command, Event, Handler, WindowId};

/// Something for the handler to see.
pub(super) enum Queued {
    Start,
    Event(WindowId, Event),
    /// a native mark transition. keep the displaced mark until delivery
    /// in case a running callback supersedes its input description.
    Mark(
        WindowId,
        crate::TextEvent,
        crate::Time,
        Option<input::Marked>,
    ),
    /// keep a retired terminal in order, without its stale text or range.
    EndMark {
        window: WindowId,
        cancel: Option<crate::Time>,
    },
    BrowserHidden(WindowId),
    FallbackFrame(WindowId, crate::FrameTime, Fallback),
    Command(Command),
    /// A timer fired; stale if the token moved since `generation`.
    Timer {
        token: u64,
        generation: u64,
    },
    Wake,
    QuitWake,
}

pub(super) enum Fallback {
    Timer,
    Input(u64),
}

/// Where a system request to quit stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Terminate {
    /// No request, or it was answered.
    Idle,
    /// `AppKit` asked and the handler has not seen `QuitRequested` yet.
    Asked,
    /// The handler saw `QuitRequested`; the answer follows its return.
    Delivered,
    Deferred,
    Resolved(bool),
}

/// The delayed wheel hint belongs to one window for one handler callback.
struct WheelDispatch(Rc<WindowShared>);

impl Drop for WheelDispatch {
    fn drop(&mut self) {
        self.0.clock.end_wheel_dispatch();
    }
}

/// The handler, the host state it drives, and the re-entrancy queue.
struct Core {
    handler: RefCell<Box<dyn Handler>>,
    host: RefCell<MacHost>,
    inbox: RefCell<Inbox<Queued>>,
    wake_pending: Arc<AtomicBool>,
    quit_source: CFRetained<CFRunLoopSource>,
    quit_wake_pending: Arc<AtomicBool>,
    terminate: Cell<Terminate>,
    /// `Host::quit` ran while a system request waited for the answer.
    quit_wanted: Cell<bool>,
    quit_token: Cell<u64>,
}

thread_local! {
    // main thread only: `run` installs it and removes it on the way out.
    static CORE: RefCell<Option<Rc<Core>>> = const { RefCell::new(None) };
}

/// Hands an item to the handler, now or after the running callback.
pub(super) fn post(item: Queued) {
    // clone the Rc so no thread-local borrow is held while the handler runs.
    let core = CORE.with(|core| core.borrow().clone());
    if let Some(core) = core {
        core.post(item);
    }
}

/// every callback still queued for this window predates the new
/// description. ordinary typing and callbacks to other windows survive.
pub(super) fn retire_text(window: WindowId, marked: &mut Option<input::Marked>, keep_mark: bool) {
    CORE.with(|core| {
        if let Some(core) = core.borrow().as_ref() {
            core.inbox
                .borrow_mut()
                .retire_text(window, marked, keep_mark);
        }
    });
}

impl Inbox<Queued> {
    pub(super) fn retire_text(
        &mut self,
        window: WindowId,
        marked: &mut Option<input::Marked>,
        keep_mark: bool,
    ) {
        use crate::TextEvent;

        let mut restored = false;
        self.retain_mut(|item| match item {
            Queued::Event(id, Event::Text(TextEvent::CommitReplacing { .. }, _)) => *id != window,
            Queued::EndMark { window: id, .. } if *id == window => keep_mark,
            Queued::Mark(id, text, time, previous) if *id == window => {
                // naming another range ends the old mark at this callback.
                // a later cancel belongs to the discarded new mark, even
                // when it arrives after the inbox drains.
                let continues = match text {
                    TextEvent::Compose {
                        replacement: Some(range),
                        ..
                    } => previous.as_ref().is_some_and(|m| m.range == *range),
                    TextEvent::Compose { .. } => true,
                    _ => false,
                };
                if !restored {
                    *marked = previous.take();
                    restored = true;
                }
                // only the first terminal can close a mark the handler
                // saw. later marks in this queue were never delivered.
                if continues || !keep_mark || marked.take().is_none() {
                    return false;
                }
                let cancel = matches!(text, TextEvent::CancelCompose).then_some(*time);
                *item = Queued::EndMark { window, cancel };
                true
            }
            _ => true,
        });
    }
}

/// The main-queue half of `Waker::wake`.
pub(super) fn deliver_wake() {
    post(Queued::Wake);
}

impl Core {
    fn post(&self, item: Queued) {
        let is_start = matches!(item, Queued::Start);
        // offer in its own statement: the guard must not live across `run`.
        let offered = self.inbox.borrow_mut().offer(item, is_start);
        let Some(mut item) = offered else { return };
        loop {
            let was_start = matches!(item, Queued::Start);
            self.run(item);
            let next = self.inbox.borrow_mut().finished(was_start);
            match next {
                Some(next) => item = next,
                None => break,
            }
        }
        if self.terminate.get() == Terminate::Delivered {
            self.terminate
                .set(Terminate::Resolved(self.quit_wanted.replace(false)));
            self.quit_source.signal();
        }
    }

    fn run(&self, item: Queued) {
        // the handler calls AppKit through `Host`; an exception that gets
        // out of one of those calls ends this item, is logged, and the
        // loop goes on with the next.
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            // keep cleanup outside the closure an AppKit exception can abandon.
            let _wheel = self.wheel_dispatch(&item);
            try_appkit("handler", || {
                let mut handler = self.handler.borrow_mut();
                let mut host = self.host.borrow_mut();
                let host: &mut MacHost = &mut host;
                match item {
                    Queued::Start => handler.start(host),
                    Queued::Event(window, Event::Frame(frame)) => {
                        Self::run_frame(&mut **handler, host, window, frame);
                    }
                    Queued::FallbackFrame(window, frame, fallback) => {
                        if host.windows.get(&window).is_some_and(|w| match fallback {
                            Fallback::Timer => w.shared().begin_fallback(),
                            Fallback::Input(ticket) => w.shared().begin_input_fallback(ticket),
                        }) {
                            Self::run_frame(&mut **handler, host, window, frame);
                        }
                    }
                    Queued::Mark(window, text, time, _) => {
                        if host.windows.contains_key(&window) {
                            handler.event(host, window, Event::Text(text, time));
                        }
                    }
                    Queued::EndMark { window, cancel } => {
                        if let Some(w) = host.windows.get_mut(&window) {
                            if let Some(time) = cancel {
                                handler.event(
                                    host,
                                    window,
                                    Event::Text(crate::TextEvent::CancelCompose, time),
                                );
                            } else {
                                w.retire_composition();
                            }
                        }
                    }
                    Queued::Event(window, event) => {
                        // a frame or resize can arrive after the window closed.
                        if host.windows.contains_key(&window) {
                            handler.event(host, window, event);
                        }
                    }
                    Queued::BrowserHidden(window) => {
                        if let Some(window) = host.windows.get(&window) {
                            window.suspend_browsers();
                        }
                    }
                    Queued::Command(command) => {
                        if command == Command::QuitRequested
                            && self.terminate.get() == Terminate::Asked
                        {
                            self.terminate.set(Terminate::Delivered);
                        }
                        handler.command(host, command);
                    }
                    Queued::Timer { token, generation } => {
                        if host.timers.fire(token, generation) {
                            handler.command(host, Command::Timer(token));
                        }
                    }
                    Queued::QuitWake => {
                        self.quit_wake_pending.swap(false, Ordering::AcqRel);
                        handler.wake(host);
                    }
                    Queued::Wake => {
                        // swap, not store: the acquire half makes what the
                        // waking thread wrote before its wake visible to the
                        // handler, and a wake during the callback runs again.
                        self.wake_pending.swap(false, Ordering::AcqRel);
                        handler.wake(host);
                    }
                }
            })
        }));
        if let Err(payload) = outcome {
            die(payload.as_ref());
        }
    }

    fn wheel_dispatch(&self, item: &Queued) -> Option<WheelDispatch> {
        let Queued::Event(window, Event::Scroll(scroll)) = item else {
            return None;
        };
        let host = self.host.borrow();
        let shared = host.windows.get(window)?.shared();
        shared.clock.begin_wheel_dispatch(scroll);
        Some(WheelDispatch(Rc::clone(shared)))
    }

    /// Delivers a frame between the window's `begin_frame` and
    /// `end_frame`, which decide whether it is still wanted and keep the
    /// clock's state.
    fn run_frame(
        handler: &mut dyn Handler,
        host: &mut MacHost,
        window: WindowId,
        mut frame: crate::FrameTime,
    ) {
        let Some(shared) = host.windows.get(&window).map(|w| Rc::clone(w.shared())) else {
            return;
        };
        // the frame may have waited in the queue: stamp it on delivery.
        frame.now = super::host::media_time(objc2_quartz_core::CACurrentMediaTime());
        // an immediate or resize frame carries an estimate made when it was
        // queued, and the queue may have held it past that refresh
        if frame.kind != crate::FrameKind::Clock {
            frame.target = super::clock::refresh_after(frame.now, frame.target, frame.interval);
        }
        if !shared.begin_frame(frame) {
            return;
        }
        handler.event(host, window, Event::Frame(frame));
        // the handler may have closed the window.
        if host.windows.contains_key(&window) {
            shared.end_frame();
        }
    }

    /// Answers the system's quit request once the handler has seen it:
    /// yes if the handler called `Host::quit`, else no.
    fn settle_terminate(&self) {
        let Terminate::Resolved(quit) = self.terminate.get() else {
            return;
        };
        self.terminate.set(Terminate::Idle);
        self.quit_wanted.set(false);
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(quit);
        }
    }
}

fn make_quit_source(run_loop: &CFRunLoop) -> CFRetained<CFRunLoopSource> {
    unsafe extern "C-unwind" fn perform(_: *mut std::ffi::c_void) {
        guard(|| {
            let core = CORE.with(|slot| slot.borrow().clone());
            if let Some(core) = core {
                if core.terminate.get() == Terminate::Asked {
                    core.post(Queued::Command(Command::QuitRequested));
                }
                if core.quit_wake_pending.load(Ordering::Acquire) {
                    core.post(Queued::QuitWake);
                }
                core.settle_terminate();
            }
        });
    }
    let mut context = CFRunLoopSourceContext {
        version: 0,
        info: std::ptr::null_mut(),
        retain: None,
        release: None,
        copyDescription: None,
        equal: None,
        hash: None,
        schedule: None,
        cancel: None,
        perform: Some(perform),
    };
    // SAFETY: Core Foundation copies the context; it has no borrowed data.
    let source =
        unsafe { CFRunLoopSource::new(None, 0, &raw mut context) }.expect("AppKit quit source");
    // SAFETY: AppKit owns this process-lifetime constant.
    run_loop.add_source(
        Some(&source),
        Some(unsafe { NSModalPanelRunLoopMode }.as_ref()),
    );
    // SAFETY: Core Foundation owns this process-lifetime constant.
    run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
    source
}

/// The system asks to quit: have the handler decide, and answer later.
/// Without a handler (before `run` or after it) there is nothing to ask.
fn request_terminate() -> NSApplicationTerminateReply {
    let core = CORE.with(|core| core.borrow().clone());
    let Some(core) = core else {
        return NSApplicationTerminateReply::TerminateNow;
    };
    if core.terminate.get() != Terminate::Idle {
        return NSApplicationTerminateReply::TerminateLater;
    }
    // Posting directly can drain and reply before AppKit receives Later.
    core.quit_token
        .set(core.quit_token.get().checked_add(1).expect("quit token"));
    core.terminate.set(Terminate::Asked);
    core.quit_source.signal();
    if let Some(run_loop) = CFRunLoop::main() {
        run_loop.wake_up();
    }
    NSApplicationTerminateReply::TerminateLater
}

struct QuitSignal(CFRetained<CFRunLoopSource>);

// SAFETY: the retained source has no context data. Core Foundation permits
// signaling a source and waking its run loop from another thread.
unsafe impl Send for QuitSignal {}
unsafe impl Sync for QuitSignal {}

impl QuitSignal {
    fn signal(&self) {
        self.0.signal();
        if let Some(run_loop) = CFRunLoop::main() {
            run_loop.wake_up();
        }
    }
}

pub(super) fn input_drained() -> bool {
    CORE.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_none_or(|core| !core.inbox.borrow().has_queued())
    })
}

pub(super) fn quit_waker() -> Option<crate::Waker> {
    CORE.with(|slot| {
        let slot = slot.borrow();
        let core = slot.as_ref()?;
        let signal = QuitSignal(core.quit_source.clone());
        Some(crate::Waker::new(
            Arc::clone(&core.quit_wake_pending),
            Arc::new(move || signal.signal()),
        ))
    })
}

pub(super) fn defer_quit() -> Option<u64> {
    CORE.with(|slot| {
        let slot = slot.borrow();
        let core = slot.as_ref()?;
        if core.terminate.get() != Terminate::Delivered {
            return None;
        }
        core.terminate.set(Terminate::Deferred);
        Some(core.quit_token.get())
    })
}

pub(super) fn resolve_quit(token: u64, accept: bool) {
    CORE.with(|slot| {
        if let Some(core) = slot.borrow().as_ref()
            && core.terminate.get() == Terminate::Deferred
            && core.quit_token.get() == token
        {
            core.terminate.set(Terminate::Resolved(accept));
            core.quit_source.signal();
            if let Some(loop_) = CFRunLoop::main() {
                loop_.wake_up();
            }
        }
    });
}

/// `Host::quit`: end the run loop, or, when the system asked to quit,
/// tell the system yes after the callback returns.
pub(super) fn quit(mtm: MainThreadMarker) {
    let core = CORE.with(|core| core.borrow().clone());
    if let Some(core) = core
        && core.terminate.get() != Terminate::Idle
    {
        core.quit_wanted.set(true);
        return;
    }
    stop(mtm);
}

/// Runs the application until the handler calls `Host::quit`. Returns
/// immediately, with a message on stderr, if called off the main thread.
pub fn run(handler: impl Handler + 'static) {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("ev-host: run must be called on the main thread");
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = AppDelegate::new(mtm);
    let (waker, wake_pending) = wake::waker();
    let run_loop = CFRunLoop::main().expect("AppKit main run loop");
    let quit_source = make_quit_source(&run_loop);
    let core = Rc::new(Core {
        handler: RefCell::new(Box::new(handler)),
        host: RefCell::new(MacHost::new(mtm, delegate.clone(), waker)),
        inbox: RefCell::new(Inbox::new()),
        wake_pending,
        quit_source: quit_source.clone(),
        quit_wake_pending: Arc::new(AtomicBool::new(false)),
        terminate: Cell::new(Terminate::Idle),
        quit_wanted: Cell::new(false),
        quit_token: Cell::new(0),
    });
    CORE.with(|slot| *slot.borrow_mut() = Some(core));
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // AppKit drops key-ups of command combinations; the monitor sees them.
    let _key_up_monitor = input::install_key_up_monitor();
    app.run();
    quit_source.invalidate();
    // drop the handler and its windows before the delegate goes.
    let core = CORE.with(|slot| slot.borrow_mut().take());
    drop(core);
}

/// Ends `NSApplication::run`. `stop:` only takes effect after an event, so
/// an application-defined event follows it to make the loop notice.
pub(super) fn stop(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    app.stop(None);
    if let Some(wakeup) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        0,
        0,
        0,
    ) {
        app.postEvent_atStart(&wakeup, true);
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the class has
    // no ivars and no Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "EvHostAppDelegate"]
    pub(super) struct AppDelegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for AppDelegate {}

    // SAFETY: the signatures below match the NSApplicationDelegate ones.
    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            guard(|| {
                menu::install(self.mtm(), self, &[], true);
                post(Queued::Start);
                // an unbundled binary starts behind other apps without this.
                #[allow(deprecated)]
                NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
            });
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            // "later": cancelling would also cancel a logout when the
            // handler then quits. The host replies when the handler decided.
            guard_or(|| NSApplicationTerminateReply::TerminateNow, request_terminate)
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn terminate_after_last_window(&self, _app: &NSApplication) -> bool {
            guard(|| false)
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, visible: bool) -> bool {
            guard(|| {
                if !visible {
                    post(Queued::Command(Command::Reopen));
                }
                true
            })
        }

        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _app: &NSApplication, urls: &NSArray<NSURL>) {
            guard(|| {
                let urls = urls
                    .iter()
                    .filter_map(|url| url.absoluteString())
                    .map(|s| s.to_string())
                    .collect();
                // a launch by URL calls this before `applicationDidFinishLaunching`:
                // the inbox holds it until `start` has run.
                post(Queued::Command(Command::OpenUrls(urls)));
            });
        }
    }

    impl AppDelegate {
        // the action of every menu item the host builds; the tag carries
        // the handler's command id.
        #[unsafe(method(menuItemChosen:))]
        fn menu_item_chosen(&self, item: &NSMenuItem) {
            guard(|| {
                if let Ok(id) = u32::try_from(item.tag()) {
                    post(Queued::Command(Command::Menu(id)));
                }
            });
        }
    }
);

impl AppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: NSObject's `init` has this signature.
        unsafe { msg_send![super(this), init] }
    }

    /// The selector menu items send.
    pub(super) fn action() -> objc2::runtime::Sel {
        sel!(menuItemChosen:)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TextEvent, Time};

    #[test]
    fn republishing_drops_only_dependent_callbacks_in_that_window() {
        let (a, b) = (WindowId(1), WindowId(2));
        let mut inbox = Inbox::new();
        assert!(inbox.offer(Queued::Start, true).is_some());
        assert!(inbox.finished(true).is_none());
        assert!(inbox.offer(Queued::Wake, false).is_some());
        let replace = || TextEvent::CommitReplacing {
            text: "X".into(),
            range: (1, 2),
        };
        let time = Time::default();
        for (window, text) in [
            (a, replace()),
            (b, replace()),
            (a, TextEvent::Commit("!".into())),
        ] {
            assert!(
                inbox
                    .offer(Queued::Event(window, Event::Text(text, time)), false)
                    .is_none()
            );
        }
        // a publishes a new description before the running callback returns.
        inbox.retire_text(a, &mut None, false);
        assert!(
            matches!(inbox.finished(false), Some(Queued::Event(id, Event::Text(TextEvent::CommitReplacing { .. }, _))) if id == b)
        );
        assert!(
            matches!(inbox.finished(false), Some(Queued::Event(id, Event::Text(TextEvent::Commit(text), _))) if id == a && text == "!")
        );
        assert!(inbox.finished(false).is_none());
    }
}
