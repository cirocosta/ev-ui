//! An explicit wait on the X socket and a private in-process wake pipe.
//! SDL still owns input decoding and reads the X socket. This backend
//! does not use SDL's cross-thread wake via X11 `ClientMessage`.

use core::ffi::c_void;
use std::cell::{Cell, RefCell};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

// SDL2's public SDL_SysWMinfo: version, subsystem, a 64-byte union.
#[repr(C)]
struct WmInfo {
    version: [u8; 3],
    subsystem: i32,
    payload: [usize; 64 / size_of::<usize>()],
}

#[link(name = "libSDL2-2.0.so.0", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn SDL_GetWindowWMInfo(window: *mut c_void, out: *mut WmInfo) -> i32;
}

#[link(name = "libX11.so.6", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn XConnectionNumber(display: *mut c_void) -> i32;
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn poll(fds: *mut PollFd, len: usize, timeout_ms: i32) -> i32;
}

const INPUT: i16 = 0x001;
const ERROR_OR_CLOSED: i16 = 0x008 | 0x010 | 0x020;

pub(super) struct Wait {
    x11: RawFd,
    reader: UnixStream,
    defer_x_until: Cell<Option<Instant>>,
    close: RefCell<Option<UnixStream>>,
}

pub(super) struct Signal(UnixStream);

pub(super) struct Ready {
    pub any: bool,
    pub x11: bool,
    pub close: bool,
}

/// SAFETY: the caller owns the SDL window through use of the display.
pub(super) unsafe fn display(window: *mut c_void) -> Result<(*mut c_void, u32), String> {
    let mut info = WmInfo {
        version: super::sdl::linked_version(),
        subsystem: 0,
        payload: [0; 64 / size_of::<usize>()],
    };
    // SAFETY: the request/output is ABI-compatible and initialized.
    if unsafe { SDL_GetWindowWMInfo(window, &raw mut info) } == 0
        || info.subsystem != 2
        || info.payload[0] == 0
    {
        return Err("explicit native wait requires an SDL2 X11 display".into());
    }
    let xid = u32::try_from(info.payload[1]).map_err(|_| "invalid X11 window ID")?;
    Ok((info.payload[0] as *mut c_void, xid))
}

impl Wait {
    /// SAFETY: the caller owns the display through use of this result.
    /// the borrowed fd never escapes that owner or gets read by this code.
    pub(super) unsafe fn new(display: *mut c_void) -> Result<(Self, Arc<Signal>), String> {
        // SAFETY: SDL keeps this display open until the window closes.
        let x11 = unsafe { XConnectionNumber(display) };
        if x11 < 0 {
            return Err("X11 display returned no connection fd".into());
        }
        let (reader, writer) = UnixStream::pair().map_err(|e| e.to_string())?;
        reader.set_nonblocking(true).map_err(|e| e.to_string())?;
        writer.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok((
            Self {
                x11,
                reader,
                defer_x_until: Cell::new(None),
                close: RefCell::new(None),
            },
            Arc::new(Signal(writer)),
        ))
    }

    pub(super) fn set_close_source(&self, reader: UnixStream) -> io::Result<()> {
        reader.set_nonblocking(true)?;
        *self.close.borrow_mut() = Some(reader);
        Ok(())
    }

    /// One normal close request per bounded batch of bytes. EOF disables
    /// the source so a closed producer cannot cause an idle spin.
    pub(super) fn close_pending(&self) -> io::Result<bool> {
        let mut source = self.close.borrow_mut();
        let Some(reader) = source.as_ref() else {
            return Ok(false);
        };
        let mut bytes = [0u8; 256];
        match (&*reader).read(&mut bytes) {
            Ok(0) => {
                *source = None;
                Ok(false)
            }
            Ok(_) => Ok(true),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn wait(&self, timeout_ms: i32) -> io::Result<Ready> {
        let backoff = self
            .defer_x_until
            .get()
            .map(|until| until.saturating_duration_since(Instant::now()))
            .filter(|d| !d.is_zero());
        #[allow(clippy::cast_possible_truncation)] // the backoff is at most one millisecond
        let timeout_ms = backoff.map_or(timeout_ms, |d| {
            timeout_ms.min(d.as_nanos().div_ceil(1_000_000) as i32)
        });
        let mut fds = [
            PollFd {
                fd: if backoff.is_some() { -1 } else { self.x11 },
                events: INPUT,
                revents: 0,
            },
            PollFd {
                fd: self.reader.as_raw_fd(),
                events: INPUT,
                revents: 0,
            },
            PollFd {
                fd: self.close.borrow().as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: INPUT,
                revents: 0,
            },
        ];
        // SAFETY: the initialized descriptors remain live throughout.
        let len = if fds[2].fd < 0 { 2 } else { 3 };
        let n = unsafe { poll(fds.as_mut_ptr(), len, timeout_ms) };
        if n < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(Ready {
                    any: true,
                    x11: false,
                    close: self.close_pending()?,
                })
            } else {
                Err(error)
            };
        }
        if fds[..2].iter().any(|fd| fd.revents & ERROR_OR_CLOSED != 0) {
            return Err(io::Error::other("native event descriptor closed"));
        }
        if fds[1].revents & INPUT != 0 {
            let mut scratch = [0u8; 256];
            // A bounded drain; if producers fill it continuously, the
            // event loop still gets a chance to process input/timers.
            match (&self.reader).read(&mut scratch) {
                Ok(_) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(Ready {
            any: n > 0,
            x11: fds[0].revents & INPUT != 0,
            close: fds[2].revents != 0 && self.close_pending()?,
        })
    }

    /// GLX can wake the X fd without yielding an SDL event (and can
    /// race SDL for already buffered messages). Never repeat that poll
    /// in a tight loop; the private wake fd remains enabled.
    pub(super) fn unproductive_x(&self) {
        self.defer_x_until
            .set(Some(Instant::now() + Duration::from_millis(1)));
    }
}

impl Signal {
    pub(super) fn notify(&self) {
        // Full means a wake is already readable; closed means the owner
        // is exiting. No blocking, allocation, or Xlib call here.
        let _ = (&self.0).write(&[1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_source_buffers_and_detaches_at_eof() {
        let (reader, _writer) = UnixStream::pair().unwrap();
        let (x, _remote) = UnixStream::pair().unwrap();
        let wait = Wait {
            x11: x.as_raw_fd(),
            reader,
            defer_x_until: Cell::new(None),
            close: RefCell::new(None),
        };
        let (source, mut notify) = UnixStream::pair().unwrap();
        wait.set_close_source(source).unwrap();
        assert!(!wait.close_pending().unwrap());
        notify.write_all(&[1, 2]).unwrap();
        assert!(wait.close_pending().unwrap());
        assert!(!wait.close_pending().unwrap());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            notify.write_all(&[1]).unwrap();
        })
        .join()
        .unwrap();
        assert!(wait.wait(100).unwrap().close);
        assert!(wait.wait(10).unwrap().any); // EOF is consumed once.
        assert!(wait.close.borrow().is_none());
        assert!(!wait.wait(10).unwrap().any);
    }

    #[test]
    fn private_wake_does_not_need_x_traffic() {
        let (reader, writer) = UnixStream::pair().unwrap();
        let (x, _remote) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        writer.set_nonblocking(true).unwrap();
        let wait = Wait {
            x11: x.as_raw_fd(),
            reader,
            defer_x_until: Cell::new(None),
            close: RefCell::new(None),
        };
        assert!(!wait.wait(0).unwrap().any);
        let signal = Arc::new(Signal(writer));
        std::thread::spawn({
            let signal = signal.clone();
            move || signal.notify()
        })
        .join()
        .unwrap();
        assert!(wait.wait(5).unwrap().any);
        assert!(!wait.wait(0).unwrap().any);
        signal.notify();
        assert!(wait.wait(5).unwrap().any);
    }
}
