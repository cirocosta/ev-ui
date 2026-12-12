//! Deferred host effects run after declaration without creating an idle clock.

use std::cell::Cell;
use std::rc::Rc;

use crate::common::Rig;
use ev_host::Host;

#[test]
fn a_host_effect_observes_the_build_and_schedules_no_extra_frame() {
    let builds = Rc::new(Cell::new(0));
    let built = Rc::clone(&builds);
    let mut rig = Rig::new(200.0, 100.0, 1.0, move |_| built.set(built.get() + 1));
    let before = builds.get();
    let calls = Rc::new(Cell::new(0));
    let called = Rc::clone(&calls);
    rig.script.handler_mut().app_mut().after_build = Some(Box::new(move |cx| {
        assert!(builds.get() > before, "declaration precedes the hook");
        called.set(called.get() + 1);
        cx.host().activate();
    }));
    rig.script.handler_mut().app_mut().wake_result = true;
    rig.script.host().waker().wake();
    assert!(rig.script.wake_pending());
    assert_eq!(rig.settle(), 1);
    assert_eq!(calls.get(), 1);
    assert_eq!(rig.script.host().activations(), 1);
    assert_eq!(rig.settle(), 0);
    assert_eq!(calls.get(), 1, "idle checks do not call the hook");
}
