//! A stalled selection owner must not stall SDL input or redraws.
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::{Duration, Instant};

use ev_draw::linux_egl::SdlWake;
use ev_host::{Event, Key, KeyState, PointerKind};
use rustix::event::{PollFd, PollFlags, poll};
use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt, CreateWindowAux, EventMask, Property, WindowClass,
};
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

use crate::Id;
use crate::input::UiEvent;

pub(crate) struct Paste {
    requests: SyncSender<mpsc::Sender<Option<String>>>,
    pending: Option<Pending>,
}

struct Pending {
    press: UiEvent,
    release: Option<UiEvent>,
    reply: Receiver<Option<String>>,
    local: Option<String>,
    focus: Option<Id>,
}

impl Paste {
    pub(in crate::linux) fn channel() -> (Self, Receiver<mpsc::Sender<Option<String>>>) {
        let (requests, rx) = mpsc::sync_channel(1);
        (
            Self {
                requests,
                pending: None,
            },
            rx,
        )
    }

    pub fn new(wake: SdlWake) -> Result<Self, String> {
        // one active transfer and at most one waiting. never join a
        // misbehaving X server on window close.
        let (paste, rx) = Self::channel();
        std::thread::Builder::new()
            .name("ev-paste".into())
            .spawn(move || {
                for reply in rx {
                    if reply
                        .send(selection().ok().filter(|s| !s.is_empty()))
                        .is_ok()
                    {
                        wake.signal();
                    }
                }
            })
            .map_err(|e| format!("could not start clipboard reader: {e}"))?;
        Ok(paste)
    }

    pub fn request(&mut self, press: UiEvent, focus: Option<Id>) {
        let (tx, reply) = mpsc::channel();
        self.pending = self.requests.try_send(tx).ok().map(|()| Pending {
            press,
            release: None,
            local: None,
            reply,
            focus,
        });
    }

    pub fn finish_frame(&mut self, copy: Option<&str>) {
        if let Some(pending) = &mut self.pending {
            // A forwarded opener can target a field that did not exist
            // until this build. Only that field may receive the reply now.
            if pending.press.forwarded {
                pending.focus = pending.press.target;
            }
            // A copy earlier in this batch wins over a selection sampled
            // before SDL published it.
            if let Some(text) = copy {
                pending.local = Some(text.to_owned());
            }
        }
    }

    // Hold the matching key-up behind the paste. New editing input or
    // loss of focus supersedes a pending transfer, even if focus returns.
    pub fn defer(&mut self, event: &UiEvent) -> bool {
        let Some(pending) = &mut self.pending else {
            return false;
        };
        if let (Event::Key(press), Event::Key(key)) = (&pending.press.event, &event.event)
            && key.state == KeyState::Up
            && key.code == press.code
        {
            pending.release = Some(event.clone());
            return true;
        }
        false
    }

    pub fn cancel_on(&mut self, event: &Event) {
        if self.pending.is_some()
            && match event {
                Event::Focus(false) | Event::Visibility(false) | Event::Text(..) => true,
                Event::Pointer(p) => p.kind == PointerKind::Down,
                Event::Key(k) => {
                    k.state == KeyState::Down
                        && !matches!(k.key, Key::Control | Key::Shift | Key::Alt | Key::Meta)
                }
                _ => false,
            }
        {
            self.pending = None;
        }
    }

    pub fn poll(
        &mut self,
        focus: Option<Id>,
    ) -> Option<(UiEvent, Option<UiEvent>, Option<String>)> {
        let pending = self.pending.as_mut()?;
        if pending.focus != focus {
            self.pending = None;
            return None;
        }
        let text = if let Some(text) = pending.local.take() {
            Some(text)
        } else {
            match pending.reply.try_recv() {
                Ok(text) => text,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => None,
            }
        };
        let pending = self.pending.take()?;
        Some((pending.press, pending.release, text))
    }
}

// Use a private connection and requestor window for each transfer. No
// Xlib or SDL handles cross threads and late events die with the window.
fn selection() -> Result<String, Box<dyn std::error::Error>> {
    const LIMIT: u32 = 16 * 1024 * 1024;
    let (conn, screen) = x11rb::connect(None)?;
    let window = conn.generate_id()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        conn.setup().roots[screen].root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    let clipboard = conn.intern_atom(false, b"CLIPBOARD")?;
    let utf8 = conn.intern_atom(false, b"UTF8_STRING")?;
    let incr = conn.intern_atom(false, b"INCR")?;
    let clipboard = clipboard.reply()?.atom;
    let utf8 = utf8.reply()?.atom;
    let incr = incr.reply()?.atom;
    conn.convert_selection(window, clipboard, utf8, utf8, CURRENT_TIME)?;
    conn.flush()?;

    let deadline = Instant::now() + Duration::from_secs(1);
    let mut bytes = Vec::new();
    let mut incremental = false;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match conn.poll_for_event()? {
            None => {
                poll(
                    &mut [PollFd::new(conn.stream(), PollFlags::IN)],
                    Some(&left.try_into()?),
                )?;
                continue;
            }
            Some(XEvent::SelectionNotify(e))
                if !incremental
                    && e.requestor == window
                    && e.selection == clipboard
                    && e.target == utf8 =>
            {
                if e.property != utf8 {
                    return Err("no UTF-8 selection".into());
                }
            }
            Some(XEvent::PropertyNotify(e))
                if incremental
                    && e.window == window
                    && e.atom == utf8
                    && e.state == Property::NEW_VALUE => {}
            _ => continue,
        }
        // Deleting each property acknowledges the chunk to INCR senders.
        let remaining = LIMIT - u32::try_from(bytes.len())?;
        let part = conn
            .get_property(true, window, utf8, AtomEnum::ANY, 0, remaining.div_ceil(4))?
            .reply()?;
        if !incremental && part.type_ == incr && part.bytes_after == 0 {
            incremental = true;
            continue;
        }
        if part.type_ != utf8
            || part.format != 8
            || part.bytes_after != 0
            || part.value.len() > remaining as usize
        {
            return Err("invalid or oversized selection".into());
        }
        if !incremental {
            return Ok(String::from_utf8(part.value)?);
        }
        if part.value.is_empty() {
            return Ok(String::from_utf8(bytes)?);
        }
        bytes.extend(part.value);
    }
    Err("selection timed out".into())
}
