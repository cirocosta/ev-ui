//! The firewall between Rust and Objective-C frames. Two kinds of unwind
//! must never cross it, and both used to end the process with no useful
//! record:
//!
//! - a Rust panic unwinding into Objective-C frames is undefined behavior,
//!   so every method that `AppKit` or `QuartzCore` can call wraps its body
//!   in [`guard`]/[`guard_or`]; a panic prints what happened and aborts;
//! - an Objective-C exception reaching a Rust frame that is a
//!   `catch_unwind` boundary makes the runtime print "Rust cannot catch
//!   foreign exceptions" and abort, naming nothing. The same guard also
//!   catches the exception ([`objc2::exception::catch`]), logs its name
//!   and reason to stderr, and returns a safe fallback so the process
//!   keeps running. [`try_appkit`] does the same around a single call into
//!   `AppKit` that can throw on data from the application.
//!
//! Nothing allocates unless an exception is caught: the happy path is one
//! `catch` trampoline call, no heap.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use objc2::exception::{self, Exception};
use objc2::runtime::AnyObject;
use objc2_foundation::NSException;

/// Runs `f` for a callback that returns nothing or a type with a default
/// (`false`, a zero range, `None`): a panic aborts, an Objective-C
/// exception is logged and the default returned.
pub(super) fn guard<R: Default>(f: impl FnOnce() -> R) -> R {
    guard_or(R::default, f)
}

/// Runs `f`; if it panics, reports the panic and aborts; if it raises an
/// Objective-C exception, logs it and returns `fallback()`.
pub(super) fn guard_or<R>(fallback: impl FnOnce() -> R, f: impl FnOnce() -> R) -> R {
    match catch_unwind(AssertUnwindSafe(|| try_appkit("callback", f))) {
        Ok(Some(value)) => value,
        Ok(None) => fallback(),
        Err(payload) => die(payload.as_ref()),
    }
}

/// Runs `f`, which calls into `AppKit`; an Objective-C exception it
/// raises is logged with `what` and becomes `None`.
pub(super) fn try_appkit<R>(what: &str, f: impl FnOnce() -> R) -> Option<R> {
    // the closure's captures are not observed after an exception:
    // a caller that sees `None` takes a fallback, and the state a
    // half-run AppKit call could leave is AppKit's own.
    match exception::catch(AssertUnwindSafe(f)) {
        Ok(value) => Some(value),
        Err(exception) => {
            report(what, exception.as_deref());
            None
        }
    }
}

/// Prints an exception's name and reason.
fn report(what: &str, exception: Option<&Exception>) {
    let (name, reason) = describe(exception);
    eprintln!("ev-host: {what}: Objective-C exception {name}: {reason}");
    // the stack of the throw site, which `catch` has already unwound past.
    if let Some(e) = exception.and_then(|e| AnyObject::downcast_ref::<NSException>(e)) {
        for (i, frame) in e.callStackSymbols().iter().take(24).enumerate() {
            eprintln!("ev-host:   #{i} {frame}");
        }
    }
}

/// The name and reason of a caught exception; `NSException`'s own when it
/// is one, else its description.
fn describe(exception: Option<&Exception>) -> (String, String) {
    let Some(exception) = exception else {
        return ("(nil)".into(), "(no exception object)".into());
    };
    let object: &AnyObject = exception;
    match object.downcast_ref::<NSException>() {
        Some(e) => (
            e.name().to_string(),
            e.reason()
                .map_or_else(|| "(no reason)".into(), |r| r.to_string()),
        ),
        None => ("(not an NSException)".into(), format!("{exception:?}")),
    }
}

/// Prints the panic message and aborts the process.
pub(super) fn die(payload: &dyn Any) -> ! {
    let what = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(non-string payload)");
    eprintln!("ev-host: a callback panicked ({what}); aborting rather than unwind through AppKit");
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use objc2::msg_send;
    use objc2_foundation::NSString;

    use super::*;

    fn raise() {
        let name = NSString::from_str("EvTestException");
        let reason = NSString::from_str("raised by a test");
        // SAFETY: two valid strings and no user info.
        let exception =
            unsafe { NSException::exceptionWithName_reason_userInfo(&name, Some(&reason), None) };
        // SAFETY: `raise` takes no arguments and does not return normally.
        let _: () = unsafe { msg_send![&*exception, raise] };
    }

    #[test]
    fn an_exception_becomes_none_and_the_value_passes_through() {
        assert_eq!(try_appkit("test", || 7), Some(7));
        assert_eq!(try_appkit("test", raise), None);
    }

    #[test]
    fn a_guarded_callback_falls_back_on_an_exception() {
        assert_eq!(guard_or(|| 1, || 2), 2);
        assert_eq!(
            guard_or(
                || 1,
                || -> i32 {
                    raise();
                    2
                }
            ),
            1
        );
        assert!(!guard(|| -> bool {
            raise();
            true
        }));
    }

    #[test]
    fn the_report_names_the_exception() {
        let caught = exception::catch(AssertUnwindSafe(raise)).expect_err("raised");
        let (name, reason) = describe(caught.as_deref());
        assert_eq!(
            (name.as_str(), reason.as_str()),
            ("EvTestException", "raised by a test")
        );
    }
}
