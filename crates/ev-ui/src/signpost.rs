//! Signposts: named intervals of time that a recording of the process
//! keeps on the clock, process and thread of its CPU samples, so a
//! profile can say where the time of a frame, or of one phase of the
//! slow frames, went. On macOS they are `os_signpost` intervals among the
//! points of interest (`ev_host::signpost`); elsewhere nothing is emitted.
//!
//! They are off unless the process was started with `EV_UI_SIGNPOSTS=1`.
//! Without it an interval costs one atomic load and nothing reaches the
//! system, so a tool that attaches to a running process finds no
//! intervals. Record from the start:
//!
//! ```sh
//! xcrun xctrace record --template 'Time Profiler' --env EV_UI_SIGNPOSTS=1 \
//!     --output app.trace --launch -- target/release/your-app
//! ```
//!
//! The driver opens `frame` around every frame it builds, labelled
//! `serial=N`, and inside it `build`, `layout`, `hash`, `paint` and
//! `render`, each over the stretch that [`crate::PhaseTimes`] times. `N`
//! counts the frames of that driver from 1: it is what
//! [`crate::FrameStats::frames`] reads once the frame is done. A frame
//! the driver skips, and a window that draws nothing, emit nothing. The
//! `serial` of the `perf` draw trace is another number: the presenter's
//! submission, which a frame that was reused or not submitted lacks.
//!
//! Six phases do not say which part of an application's own work is
//! slow. [`interval`] opens one more, under a name of the application,
//! for as long as its guard lives:
//!
//! ```
//! # use ev_ui::Ui;
//! # fn declare_rows(_: &mut Ui) {}
//! # fn declare_status(_: &mut Ui) {}
//! fn build(ui: &mut Ui) {
//!     let rows = ev_ui::signpost::interval(c"rows");
//!     declare_rows(ui);
//!     drop(rows);
//!     declare_status(ui);
//! }
//! ```
//!
//! Rules for a name:
//!
//! - it is a C string literal (`c"rows"`): the system records where the
//!   name sits in the binary, not its bytes, so a string made at run time
//!   reads as an empty name in the recording;
//! - `frame`, `build`, `layout`, `hash`, `paint` and `render` are the
//!   driver's;
//! - intervals of one name on one thread must nest: one that opens
//!   inside another ends before it. Guards that drop in scope order do.
//!
//! An interval belongs to the thread that opened it: its guard is not
//! `Send`, so it drops there. Any thread may open one, not only the one
//! that runs the frame.
//!
//! Input is not marked. It is handled between frames, and an interval
//! for each event would emit while a window is idle.
//!
//! Cost while on: no interval allocates, and each costs its two
//! emissions. A frame pays for six: about 2 us at the median and 10 us
//! at the 95th percentile when frames come 8.3 ms apart
//! (`ev_host::mac::signpost` has the measurement). The system takes them
//! whether or not a tool records, which is why they wait for the
//! variable.

use std::ffi::CStr;
use std::marker::PhantomData;

use ev_host::signpost;

const FRAME: &CStr = c"frame";

/// An open interval. It ends when dropped, so a return or a panic
/// between its two ends still closes it.
///
/// A recording puts an interval on the thread that began it, and reads
/// an end from another thread as the end of another interval. The guard
/// therefore stays on its thread:
///
/// ```compile_fail
/// let guard = ev_ui::signpost::interval(c"rows");
/// std::thread::spawn(move || drop(guard));
/// ```
#[must_use = "the interval ends when this is dropped"]
pub struct Interval {
    open: Option<signpost::Open>,
    #[cfg(test)]
    name: &'static CStr,
    /// A raw pointer is neither `Send` nor `Sync`, and so is what
    /// holds one.
    on_its_thread: PhantomData<*const ()>,
}

impl Drop for Interval {
    fn drop(&mut self) {
        #[cfg(test)]
        recorded::push(recorded::Mark::End(self.name));
        if let Some(open) = self.open.take() {
            open.end();
        }
    }
}

/// Opens an interval called `name` on the calling thread, until the
/// guard drops. See the [module](self) for what a name must be.
pub fn interval(name: &'static CStr) -> Interval {
    #[cfg(test)]
    recorded::push(recorded::Mark::Begin(name, None));
    Interval {
        open: signpost::begin(name),
        #[cfg(test)]
        name,
        on_its_thread: PhantomData,
    }
}

/// Opens the interval of the driver's frame number `serial`.
pub(crate) fn frame(serial: u64) -> Interval {
    #[cfg(test)]
    recorded::push(recorded::Mark::Begin(FRAME, Some(serial)));
    Interval {
        open: signpost::begin_serial(FRAME, serial),
        #[cfg(test)]
        name: FRAME,
        on_its_thread: PhantomData,
    }
}

/// What the intervals of a thread opened and closed, for the tests:
/// the intent, whether or not the switch is on and the system takes it.
#[cfg(test)]
pub(crate) mod recorded {
    use std::cell::RefCell;
    use std::ffi::CStr;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Mark {
        /// A name, and the serial of its label if it has one.
        Begin(&'static CStr, Option<u64>),
        End(&'static CStr),
    }

    thread_local! {
        static MARKS: RefCell<Option<Vec<Mark>>> = const { RefCell::new(None) };
    }

    pub(super) fn push(mark: Mark) {
        MARKS.with_borrow_mut(|marks| {
            if let Some(marks) = marks {
                marks.push(mark);
            }
        });
    }

    /// Runs `work` and returns what it opened and closed on this thread,
    /// in order, even if it panicked.
    pub(crate) fn during<R>(work: impl FnOnce() -> R) -> (Vec<Mark>, std::thread::Result<R>) {
        MARKS.set(Some(Vec::new()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        (MARKS.take().unwrap_or_default(), result)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::{Arc, Weak};

    use ev_draw::arena::{Arena, HeapBlocks};
    use ev_draw::atlas::Atlas;
    use ev_draw::color::Palette;
    use ev_draw::frame::Frame;
    use ev_draw::render::RenderStats;
    use ev_draw::text::FixedShaper;
    use ev_host::{Event, FrameTime, Script, Window, WindowId, WindowOptions};

    use super::recorded::{Mark, during};
    use super::*;
    use crate::{App, Driver, PaintCx, Presenter, Theme, Ui};

    /// Panics in `build` while the flag is set.
    struct Probe(Rc<Cell<bool>>);

    impl App for Probe {
        fn build(&mut self, _: &mut Ui) {
            assert!(!self.0.get(), "the build was told to fail");
        }
    }

    /// Opens intervals of its own, as an application would.
    struct Named;

    impl App for Named {
        fn build(&mut self, _: &mut Ui) {
            let _rows = interval(c"rows");
            drop(interval(c"row"));
        }

        fn paint(&mut self, _: &mut PaintCx) {
            let _ink = interval(c"ink");
        }
    }

    /// Submits every frame, and can say the display dropped the last one.
    #[derive(Default)]
    struct Watched {
        serial: u64,
        dropped: Cell<u64>,
        signal: Cell<Option<Weak<dyn Fn() + Send + Sync>>>,
    }

    impl Watched {
        fn report_drop(&self) {
            self.dropped.set(self.serial);
            if let Some(signal) = self.signal.take().and_then(|signal| signal.upgrade()) {
                signal();
            }
        }
    }

    impl Presenter for Watched {
        fn wake_on_drop(&mut self, signal: Option<&Arc<dyn Fn() + Send + Sync>>) -> bool {
            self.signal.set(signal.map(Arc::downgrade));
            signal.is_some()
        }

        fn present(
            &mut self,
            _: &Frame,
            _: &Palette,
            _: &mut dyn Window,
            _: &FrameTime,
        ) -> RenderStats {
            self.serial += 1;
            RenderStats::default()
        }

        fn serial(&self) -> u64 {
            self.serial
        }

        fn was_dropped(&self, serial: u64) -> bool {
            serial > 0 && self.dropped.get() == serial
        }
    }

    type Rig = (Script<Driver<Probe, Watched>>, WindowId, Rc<Cell<bool>>);

    fn rig() -> Rig {
        let fail = Rc::new(Cell::new(false));
        let (script, window) = script(Probe(fail.clone()));
        (script, window, fail)
    }

    fn script<A: App>(app: A) -> (Script<Driver<A, Watched>>, WindowId) {
        let script = Script::new(Driver::new(
            app,
            Watched::default(),
            Arc::new(FixedShaper),
            Atlas::default(),
            Arena::new(Arc::new(HeapBlocks::new()), 1 << 14),
            WindowOptions::default(),
            Theme::dark(&FixedShaper),
        ));
        let window = script.windows()[0];
        (script, window)
    }

    /// What one whole frame emits: its phases in order, one after the
    /// other, all inside `frame`.
    fn whole_frame(serial: u64) -> Vec<Mark> {
        let mut marks = vec![Mark::Begin(c"frame", Some(serial))];
        for phase in [c"build", c"layout", c"hash", c"paint", c"render"] {
            marks.extend([Mark::Begin(phase, None), Mark::End(phase)]);
        }
        marks.push(Mark::End(c"frame"));
        marks
    }

    #[test]
    fn a_frame_emits_its_phases_in_order_inside_a_numbered_frame() {
        let (mut script, window, _) = rig();
        for serial in 1..=3 {
            let (marks, drawn) = during(|| script.frame(window));
            assert_eq!(drawn.ok(), Some(true));
            assert_eq!(marks, whole_frame(serial));
            assert_eq!(script.handler().stats().frames, serial);
            script.send(window, Event::Visibility(true));
        }
    }

    #[test]
    fn an_applications_intervals_sit_inside_the_phase_that_ran_them() {
        let (mut script, window) = script(Named);
        let (marks, drawn) = during(|| script.frame(window));
        assert_eq!(drawn.ok(), Some(true));
        let mut expected = whole_frame(1);
        // inside build: `row` opens and ends while `rows` is open
        expected.splice(
            2..2,
            [
                Mark::Begin(c"rows", None),
                Mark::Begin(c"row", None),
                Mark::End(c"row"),
                Mark::End(c"rows"),
            ],
        );
        let paint = expected
            .iter()
            .position(|mark| *mark == Mark::End(c"paint"))
            .unwrap();
        expected.splice(paint..paint, [Mark::Begin(c"ink", None), Mark::End(c"ink")]);
        assert_eq!(marks, expected);
    }

    #[test]
    fn an_idle_window_emits_nothing() {
        let (mut script, window, _) = rig();
        assert!(script.frame(window));
        let (marks, drawn) = during(|| {
            // input that changes nothing asks for no frame
            script.send(window, Event::Focus(true));
            script.frame(window)
        });
        assert_eq!(drawn.ok(), Some(false));
        assert_eq!(marks, []);
    }

    #[test]
    fn a_retry_the_driver_skips_emits_nothing_and_takes_no_number() {
        let (mut script, window, _) = rig();
        assert!(script.frame(window));
        script.handler().presenter().report_drop();
        assert!(script.wake_pending(), "the drop asks for a retry");
        script.send(window, Event::Visibility(false));
        // the host delivers the frame it already queued; the driver
        // returns from it before it builds anything.
        let (marks, delivered) = during(|| script.frame(window));
        assert_eq!(delivered.ok(), Some(true));
        assert_eq!(marks, []);
        assert_eq!(script.handler().stats().frames, 1);

        script.send(window, Event::Visibility(true));
        let (marks, drawn) = during(|| script.frame(window));
        assert_eq!(drawn.ok(), Some(true));
        assert_eq!(marks, whole_frame(2));
    }

    #[test]
    fn a_panic_in_build_closes_build_and_then_the_frame() {
        let (mut script, window, fail) = rig();
        fail.set(true);
        let (marks, drawn) = during(|| script.frame(window));
        assert!(drawn.is_err());
        assert_eq!(
            marks,
            [
                Mark::Begin(c"frame", Some(1)),
                Mark::Begin(c"build", None),
                Mark::End(c"build"),
                Mark::End(c"frame"),
            ]
        );
    }

    fn stops_early(early: bool) -> u32 {
        let _outer = frame(3);
        let _inner = interval(c"inner");
        if early {
            return 1;
        }
        2
    }

    #[test]
    fn an_interval_ends_where_its_guard_drops() {
        let (marks, result) = during(|| {
            let outer = interval(c"outer");
            let inner = interval(c"inner");
            drop(inner);
            drop(outer);
        });
        assert!(result.is_ok());
        assert_eq!(
            marks,
            [
                Mark::Begin(c"outer", None),
                Mark::Begin(c"inner", None),
                Mark::End(c"inner"),
                Mark::End(c"outer"),
            ]
        );
    }

    #[test]
    fn an_early_return_closes_every_open_interval_innermost_first() {
        let closed = [
            Mark::Begin(c"frame", Some(3)),
            Mark::Begin(c"inner", None),
            Mark::End(c"inner"),
            Mark::End(c"frame"),
        ];
        for early in [true, false] {
            let (marks, result) = during(|| stops_early(early));
            assert_eq!(result.ok(), Some(if early { 1 } else { 2 }));
            assert_eq!(marks, closed, "early: {early}");
        }
    }

    #[test]
    fn a_panic_closes_every_open_interval() {
        let (marks, result) = during(|| {
            let _outer = interval(c"outer");
            let _inner = interval(c"inner");
            panic!("inside both");
        });
        assert!(result.is_err());
        assert_eq!(
            marks[2..],
            [Mark::End(c"inner"), Mark::End(c"outer")],
            "{marks:?}"
        );
    }

    #[test]
    fn marks_are_kept_only_inside_during() {
        drop(interval(c"unseen"));
        let (marks, _) = during(|| ());
        assert_eq!(marks, []);
    }
}
