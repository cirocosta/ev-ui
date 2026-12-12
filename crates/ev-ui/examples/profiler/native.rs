//! Open the normal window stack but route its events through the same
//! measured session as the scripted host.

use std::cell::Cell;
use std::rc::Rc;

use crate::{Profiler, Session, window_options};
use ev_host::{Command, Event, Handler, Host, WindowId};
use ev_ui::{MetalPresenter, Theme, WindowConfig};

pub fn run() -> Result<(), String> {
    let result = Rc::new(Cell::new(None));
    ev_host::mac::run(Window {
        result: result.clone(),
        session: None,
    });
    result.take().ok_or("host did not start")?
}

struct Window {
    result: Rc<Cell<Option<Result<(), String>>>>,
    session: Option<Session<MetalPresenter>>,
}

impl Handler for Window {
    fn start(&mut self, host: &mut dyn Host) {
        let config = WindowConfig {
            options: window_options(),
            ..WindowConfig::default()
        };
        let opened = config.open(
            host,
            |cx| Profiler::new(cx.shaper.clone(), cx.atlas.clone(), crate::HISTORY),
            |cx| Theme::dark(&*cx.shaper),
        );
        self.result.set(Some(
            opened.map(|(_, driver)| self.session = Some(Session(driver))),
        ));
        if self.session.is_none() {
            host.quit();
        }
    }
    fn event(&mut self, host: &mut dyn Host, window: WindowId, event: Event) {
        if let Some(s) = &mut self.session {
            s.event(host, window, event);
        }
    }
    fn command(&mut self, host: &mut dyn Host, command: Command) {
        if let Some(s) = &mut self.session {
            s.command(host, command);
        }
    }
    fn wake(&mut self, host: &mut dyn Host) {
        if let Some(s) = &mut self.session {
            s.wake(host);
        }
    }
}
