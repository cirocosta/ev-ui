//! `os_signpost` intervals: named stretches of time that a recording of
//! the process (Instruments, `xctrace`) keeps on the clock, process and
//! thread of its CPU samples. It lives here because it is a C API and the
//! rest of the toolkit forbids unsafe.
//!
//! Contract: signposts are off unless the process was started with the
//! environment variable `EV_UI_SIGNPOSTS` set to exactly `1`. The
//! variable is read once, by the first call. While off, [`begin`] returns
//! `None` before any system call, the creation of the log included: an
//! interval costs one atomic load, and nothing reaches the system. A
//! process started without the variable shows no intervals to a tool
//! that attaches later.
//!
//! While on, [`begin`] emits an interval's begin, and [`Open::end`] its
//! end, if `os_signpost_enabled` says the log takes signposts. No call
//! allocates, but the first when the variable is set: reading it copies
//! its value once. The first interval creates the log handle, which the
//! system keeps for the life of the process.
//!
//! The log is `os_log_create("ev-ui", "PointsOfInterest")`. The category
//! must be exactly that: the Time Profiler template records the points of
//! interest by default, and no other category.
//!
//! Why a switch: that category is on whether or not a tool records. The
//! system takes every signpost into its own log (`log stream --signpost`
//! shows them with no profiler attached), so `os_signpost_enabled` alone
//! would charge every process for them. The cost while on, measured on
//! macOS 27.2 on Apple silicon with no tool recording: in a loop of two
//! million, one interval, begin and end, takes 0.35 us on average. The
//! six of a frame take 0.5 us at the median in a loop, and 2 us at the
//! median, 10 us at the 95th percentile and 14 us at the 99th when the
//! frames come 8.3 ms apart, as a display paces them: the code and the
//! log are cold by then. While off, an interval takes 1.5 ns. The
//! categories that are off until a tool asks
//! (`DynamicTracing`) stay off under the Time Profiler template, so they
//! cannot stand in for the variable.
//!
//! The C API is macros (`os/signpost.h`). This calls the function they
//! expand to, `_os_signpost_emit_with_name_impl`, with the argument buffer
//! that clang's `__builtin_os_log_format` writes for the format: a header
//! of two bytes (summary flags, argument count), then per argument a
//! descriptor byte, a size byte and the value's bytes.
//!
//! Every interval takes its own id from `os_signpost_id_generate`. The
//! system pairs an end with a begin by log, name and id. The shared
//! `OS_SIGNPOST_ID_EXCLUSIVE` is only for a name that is never open twice
//! in the process, which a second window, or a worker thread of the
//! application, would break.
//!
//! Limit: the system records where a name sits in the binary image that
//! contains this code, not its bytes. A name made at run time, on the
//! heap, reads as an empty name in the recording.

use std::ffi::{CStr, c_char, c_void};
use std::num::NonZeroU64;
use std::ptr::NonNull;
use std::sync::OnceLock;

/// The environment variable that turns signposts on.
const SWITCH: &str = "EV_UI_SIGNPOSTS";

const SUBSYSTEM: &CStr = c"ev-ui";
/// `OS_LOG_CATEGORY_POINTS_OF_INTEREST`.
const CATEGORY: &CStr = c"PointsOfInterest";

/// `OS_SIGNPOST_INTERVAL_BEGIN` of `os_signpost_type_t`.
const INTERVAL_BEGIN: u8 = 1;
/// `OS_SIGNPOST_INTERVAL_END`.
const INTERVAL_END: u8 = 2;
/// `OS_SIGNPOST_ID_INVALID`. `OS_SIGNPOST_ID_NULL` is zero.
const ID_INVALID: u64 = !0;

/// The label of [`begin_serial`].
const SERIAL: &CStr = c"serial=%llu";
/// An interval without a label, and every end.
const PLAIN: &CStr = c"";

/// `struct mach_header`, only ever named by address.
#[repr(C)]
struct MachHeader {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    /// The header of the image this code is linked into; the linker
    /// defines it per image (`os/trace_base.h`).
    static __dso_handle: MachHeader;
    fn os_log_create(subsystem: *const c_char, category: *const c_char) -> *mut c_void;
    fn os_signpost_enabled(log: *mut c_void) -> bool;
    fn os_signpost_id_generate(log: *mut c_void) -> u64;
    fn _os_signpost_emit_with_name_impl(
        dso: *mut c_void,
        log: *mut c_void,
        kind: u8,
        id: u64,
        name: *const c_char,
        format: *const c_char,
        buf: *mut u8,
        size: u32,
    );
}

/// Whether a value of the variable asks for signposts: exactly `1`.
fn asked(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Whether this process was started with signposts on. The variable is
/// read once: every later call is one atomic load.
fn switched_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| asked(std::env::var(SWITCH).ok().as_deref()))
}

/// The `os_log_t` of the toolkit.
#[derive(Debug)]
struct Log(NonNull<c_void>);

// SAFETY: the logging runtime keeps one `os_log_t` per subsystem and
// category for all callers and never deallocates it (`os/log.h`,
// `os_log_create`), and the functions that take it may be called from
// any thread.
unsafe impl Send for Log {}
// SAFETY: as above; the handle is only passed to those functions.
unsafe impl Sync for Log {}

/// The log, created by the first call.
fn log() -> Option<&'static Log> {
    static LOG: OnceLock<Option<Log>> = OnceLock::new();
    LOG.get_or_init(|| {
        // SAFETY: both arguments are NUL-terminated strings that
        // outlive the call.
        NonNull::new(unsafe { os_log_create(SUBSYSTEM.as_ptr(), CATEGORY.as_ptr()) }).map(Log)
    })
    .as_ref()
}

/// Whether the system takes the log's signposts.
fn enabled(log: &Log) -> bool {
    // SAFETY: the handle came from `os_log_create` and is never released.
    unsafe { os_signpost_enabled(log.0.as_ptr()) }
}

/// The macros align their buffer to 16 bytes. Keep what they promise.
#[repr(C, align(16))]
struct Arguments<const N: usize>([u8; N]);

/// What `__builtin_os_log_format` writes for a format without arguments.
const fn no_arguments() -> Arguments<2> {
    Arguments([0, 0])
}

/// What it writes for one `%llu`: no summary flags, one argument; then a
/// public scalar (descriptor 0) of 8 bytes in native order.
fn one_u64(value: u64) -> Arguments<12> {
    let mut buf = [0, 1, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0];
    buf[4..].copy_from_slice(&value.to_ne_bytes());
    Arguments(buf)
}

fn emit<const N: usize>(
    log: &Log,
    kind: u8,
    id: NonZeroU64,
    name: &'static CStr,
    format: &'static CStr,
    mut arguments: Arguments<N>,
) {
    let Ok(size) = u32::try_from(N) else {
        return;
    };
    #[cfg(test)]
    emitted::push(emitted::Emission {
        kind,
        id,
        name,
        format,
        arguments: arguments.0.to_vec(),
    });
    // SAFETY: the dso is the address of this image's header. The log is a
    // live handle. The name and the format are NUL-terminated and live as
    // long as the process. The buffer is on this stack, holds `size`
    // bytes, and is laid out as the format says; its only argument is a
    // scalar, so the system reads no pointer out of it.
    unsafe {
        _os_signpost_emit_with_name_impl(
            (&raw const __dso_handle).cast_mut().cast(),
            log.0.as_ptr(),
            kind,
            id.get(),
            name.as_ptr(),
            format.as_ptr(),
            arguments.0.as_mut_ptr(),
            size,
        );
    }
}

/// An interval that is open in a recording. Dropping it without
/// [`Open::end`] leaves the interval open there.
#[derive(Debug)]
#[must_use = "the interval stays open in the recording until `end`"]
pub struct Open {
    log: &'static Log,
    name: &'static CStr,
    id: NonZeroU64,
}

/// Begins an interval in `log`, whatever the variable says.
fn open_in<const N: usize>(
    log: &'static Log,
    name: &'static CStr,
    format: &'static CStr,
    arguments: Arguments<N>,
) -> Option<Open> {
    if !enabled(log) {
        return None;
    }
    // SAFETY: the handle came from `os_log_create` and is never released.
    let id = unsafe { os_signpost_id_generate(log.0.as_ptr()) };
    let id = NonZeroU64::new(id).filter(|id| id.get() != ID_INVALID)?;
    emit(log, INTERVAL_BEGIN, id, name, format, arguments);
    Some(Open { log, name, id })
}

/// Begins an interval if `on`, which is what the variable said.
fn open_if<const N: usize>(
    on: bool,
    name: &'static CStr,
    format: &'static CStr,
    arguments: Arguments<N>,
) -> Option<Open> {
    // first, and alone when off: no log is created and no call is made.
    if !on {
        return None;
    }
    open_in(log()?, name, format, arguments)
}

fn open<const N: usize>(
    name: &'static CStr,
    format: &'static CStr,
    arguments: Arguments<N>,
) -> Option<Open> {
    open_if(switched_on(), name, format, arguments)
}

/// Begins an interval called `name` on the calling thread. `None`, at
/// the cost of one atomic load, unless the process was started with
/// `EV_UI_SIGNPOSTS=1`; `None` too if the system does not take the log's
/// signposts.
pub fn begin(name: &'static CStr) -> Option<Open> {
    open(name, PLAIN, no_arguments())
}

/// [`begin`], with the label `serial=N` on the occurrence.
pub fn begin_serial(name: &'static CStr, serial: u64) -> Option<Open> {
    open(name, SERIAL, one_u64(serial))
}

impl Open {
    /// Ends the interval. Nothing is emitted if the log's signposts
    /// went off while it was open.
    pub fn end(self) {
        if enabled(self.log) {
            let Self { log, name, id } = self;
            emit(log, INTERVAL_END, id, name, PLAIN, no_arguments());
        }
    }
}

/// What this thread handed to the system, for the tests.
#[cfg(test)]
mod emitted {
    use std::cell::RefCell;
    use std::ffi::CStr;
    use std::num::NonZeroU64;

    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct Emission {
        pub(super) kind: u8,
        pub(super) id: NonZeroU64,
        pub(super) name: &'static CStr,
        pub(super) format: &'static CStr,
        pub(super) arguments: Vec<u8>,
    }

    thread_local! {
        static EMITTED: RefCell<Vec<Emission>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn push(emission: Emission) {
        EMITTED.with_borrow_mut(|emitted| emitted.push(emission));
    }

    /// What was emitted on this thread since the last call.
    pub(super) fn take() -> Vec<Emission> {
        EMITTED.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // the expected bytes are what this program prints when clang builds
    // it for macOS:
    //
    //     uint8_t a[__builtin_os_log_format_buffer_size("")];
    //     __builtin_os_log_format(a, "");
    //     unsigned long long v = 0x1122334455667788ull;
    //     uint8_t b[__builtin_os_log_format_buffer_size("serial=%llu", v)];
    //     __builtin_os_log_format(b, "serial=%llu", v);
    #[test]
    fn the_argument_buffers_are_what_clang_writes() {
        assert_eq!(no_arguments().0, [0x00, 0x00]);
        assert_eq!(
            one_u64(0x1122_3344_5566_7788).0,
            [
                0x00, 0x01, 0x00, 0x08, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11
            ]
        );
        assert_eq!(one_u64(1).0, [0, 1, 0, 8, 1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(one_u64(u64::MAX).0[4..], [0xff; 8]);
    }

    #[test]
    fn the_buffer_is_aligned_like_the_macros() {
        assert_eq!(std::mem::align_of::<Arguments<2>>(), 16);
        assert_eq!(std::mem::align_of::<Arguments<12>>(), 16);
    }

    #[test]
    fn only_the_value_1_turns_signposts_on() {
        assert!(asked(Some("1")));
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some("1 "),
            Some("11"),
        ] {
            assert!(!asked(off), "{off:?}");
        }
    }

    #[test]
    fn nothing_begins_and_nothing_is_emitted_while_the_switch_is_off() {
        drop(emitted::take());
        assert!(open_if(false, c"test", PLAIN, no_arguments()).is_none());
        assert!(open_if(false, c"test", SERIAL, one_u64(7)).is_none());
        assert_eq!(emitted::take(), []);
        // the public calls go by the variable, which an ordinary run of
        // the tests has unset.
        if !switched_on() {
            assert!(begin(c"test").is_none());
            assert!(begin_serial(c"test", 7).is_none());
            assert_eq!(emitted::take(), []);
        }
    }

    // `os_signpost_type_t` in `os/signpost.h`. A recording pairs a
    // begin with an end by these values, so they are stated twice.
    #[test]
    fn the_kinds_are_the_ones_of_the_system_header() {
        assert_eq!((INTERVAL_BEGIN, INTERVAL_END), (1, 2));
    }

    // what reaches the system for one labelled interval: a begin with
    // the label, then an end with the same name and id and no label.
    #[test]
    fn an_interval_is_a_begin_and_an_end_with_one_name_and_one_id() {
        let log = log().expect("os_log_create always returns a handle");
        drop(emitted::take());
        let Some(open) = open_in(log, c"frame", SERIAL, one_u64(7)) else {
            assert!(!enabled(log), "an enabled log begins the interval");
            assert_eq!(emitted::take(), []);
            return;
        };
        let id = open.id;
        open.end();
        let emitted = emitted::take();
        // the log can go off between the two; then only the begin is there.
        assert_eq!(
            emitted.first(),
            Some(&emitted::Emission {
                kind: INTERVAL_BEGIN,
                id,
                name: c"frame",
                format: c"serial=%llu",
                arguments: vec![0, 1, 0, 8, 7, 0, 0, 0, 0, 0, 0, 0],
            })
        );
        if enabled(log) {
            assert_eq!(
                emitted[1..],
                [emitted::Emission {
                    kind: INTERVAL_END,
                    id,
                    name: c"frame",
                    format: c"",
                    arguments: vec![0, 0],
                }]
            );
        }
    }

    // past the switch, straight into the log: the system takes the
    // signposts of this category by default, so on a stock machine this
    // emits real ones; where they are off, both calls return `None`.
    #[test]
    fn intervals_take_their_own_ids_and_end() {
        let log = log().expect("os_log_create always returns a handle");
        let on = enabled(log);
        let plain = open_in(log, c"test", PLAIN, no_arguments());
        let numbered = open_in(log, c"test", SERIAL, one_u64(7));
        assert_eq!(plain.is_some(), on);
        assert_eq!(numbered.is_some(), on);
        if let (Some(a), Some(b)) = (plain, numbered) {
            assert_ne!(a.id, b.id, "each interval has its own id");
            b.end();
            a.end();
        }
    }
}
