//! Open the normal window stack but route its events through the same
//! measured session as the scripted host.

use std::cell::Cell;
use std::rc::Rc;

use crate::record::History;
use crate::stats::Summary;
use crate::trace::{Backend, Destination};
use crate::{Profiler, Session, View, window_options};
use ev_host::{Command, Event, Handler, Host, WindowId};
use ev_ui::{MetalPresenter, Theme, WindowConfig};

// The host receives this once at startup. Keep the optional baseline inline.
#[allow(clippy::large_enum_variant)]
pub enum Launch {
    Live(Option<Destination>),
    Explore(Box<crate::Explorer>),
    Replay {
        history: History,
        baseline: Option<Summary>,
    },
}

pub fn run(launch: Launch) -> Result<(), String> {
    let result = Rc::new(Cell::new(None));
    ev_host::mac::run(Window {
        result: result.clone(),
        session: None,
        launch: Some(launch),
        save: None,
    });
    result.take().ok_or("host did not start")?
}

struct Window {
    result: Rc<Cell<Option<Result<(), String>>>>,
    session: Option<Session<MetalPresenter>>,
    launch: Option<Launch>,
    save: Option<Destination>,
}

impl Window {
    // System quit can terminate the process before the run loop returns.
    // Save exactly once, before forwarding either exit request.
    fn finish(&mut self) {
        if let (Some(file), Some(session)) = (self.save.take(), &self.session)
            && let Err(error) = file.write(Backend::AppKit, &session.0.app().history)
        {
            eprintln!("could not save profiler recording: {error}");
            self.result.set(Some(Err(error)));
        }
    }
}

impl Handler for Window {
    fn start(&mut self, host: &mut dyn Host) {
        let config = WindowConfig {
            options: window_options(),
            ..WindowConfig::default()
        };
        let Some(launch) = self.launch.take() else {
            return;
        };
        let opened = config.open(
            host,
            |cx| {
                let create =
                    |capacity| Profiler::new(cx.shaper.clone(), cx.atlas.clone(), capacity);
                match launch {
                    Launch::Live(save) => {
                        self.save = save;
                        create(crate::HISTORY)
                    }
                    Launch::Explore(explorer) => {
                        let mut app = create(1);
                        app.explorer = Some(explorer);
                        app
                    }
                    Launch::Replay { history, baseline } => {
                        let mut app = create(1);
                        app.view = View::replay(&history, baseline);
                        app.history = history;
                        app
                    }
                }
            },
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
        if matches!(event, Event::CloseRequested) {
            self.finish();
        }
        if let Some(s) = &mut self.session {
            s.event(host, window, event);
        }
    }
    fn command(&mut self, host: &mut dyn Host, command: Command) {
        if command == Command::QuitRequested {
            self.finish();
        }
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
