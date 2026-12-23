//! Opens a hostile static snapshot in a real window next to a listener on
//! this machine, and checks that the page reaches it in no way, hints such
//! as `preconnect` included. An ordinary tab then opens the same listener,
//! which proves that a connection would have been seen. It has its own
//! `main` because `WebKit` needs the process main thread, and it skips,
//! exiting 0, without a window server.

#[cfg(target_os = "macos")]
mod snapshot {
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use ev_host::{
        BrowserCommand, BrowserError, BrowserEventKind, BrowserId, BrowserPlacement, Command,
        Event, Handler, Host, Rect, WindowId, WindowOptions, mac::run, native_browser_available,
    };
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;

    const SNAPSHOT: BrowserId = BrowserId(1);
    const WEB: BrowserId = BrowserId(2);
    /// How long a page may take to reach out after it is ready.
    const QUIET: Duration = Duration::from_millis(1500);
    const TIMEOUT: Duration = Duration::from_secs(20);

    struct Test {
        server: String,
        connections: Arc<AtomicU32>,
        window: Option<WindowId>,
        ready: bool,
    }

    fn hostile(server: &str) -> String {
        format!(
            "<!doctype html><head>\
             <link rel=preconnect href=\"{server}\">\
             <link rel=dns-prefetch href=\"{server}\">\
             <link rel=prefetch href=\"{server}/prefetch\">\
             <link rel=preload as=image href=\"{server}/preload\">\
             <link rel=stylesheet href=\"{server}/style\">\
             <link rel=icon href=\"{server}/icon\">\
             <meta http-equiv=refresh content=\"0;url={server}/refresh\">\
             <style>@import '{server}/import'; body {{ background: url({server}/background) }}</style>\
             </head><body>snapshot\
             <img src=\"{server}/image\"><iframe src=\"{server}/frame\"></iframe>\
             <video src=\"{server}/video\" autoplay></video>\
             <LINK rel=preconnect href=\"{server}\">\
             <iframe srcdoc=\"&lt;link rel=preconnect href={server}>\"></iframe>\
             <object data=\"{server}/object\"></object>\
             <script src=\"{server}/script\"></script>\
             <script>fetch('{server}/fetch'); location = '{server}/location'</script>\
             </body>"
        )
    }

    impl Test {
        fn browser(
            &self,
            host: &mut dyn Host,
            id: BrowserId,
            command: BrowserCommand,
        ) -> Result<(), BrowserError> {
            let window = self
                .window
                .and_then(|id| host.window(id))
                .expect("the window");
            window.browser_command(id, command)
        }
    }

    impl Handler for Test {
        fn start(&mut self, host: &mut dyn Host) {
            let id = host.open_window(WindowOptions {
                title: "static snapshot".into(),
                size: (400.0, 300.0),
                ..WindowOptions::default()
            });
            self.window = Some(id);
            let html = hostile(&self.server);
            self.browser(
                host,
                SNAPSHOT,
                BrowserCommand::OpenStaticHtml { html: html.clone() },
            )
            .expect("a snapshot opens");
            assert_eq!(
                self.browser(host, SNAPSHOT, BrowserCommand::OpenStaticHtml { html }),
                Err(BrowserError::InvalidId),
                "a live snapshot is not replaced in silence"
            );
            let rect = Rect {
                x: 0.0,
                y: 0.0,
                width: 400.0,
                height: 300.0,
            };
            host.window(id)
                .expect("the window")
                .place_browsers(&[BrowserPlacement {
                    return_to_source: None,
                    id: SNAPSHOT,
                    rect,
                    clip: rect,
                }]);
            host.set_timer(host.now() + TIMEOUT, 99);
        }

        fn event(&mut self, host: &mut dyn Host, _window: WindowId, event: Event) {
            if let Event::Browser(event) = event
                && event.id == SNAPSHOT
            {
                assert_ne!(event.kind, BrowserEventKind::Failed, "the snapshot loads");
                if event.kind == BrowserEventKind::Ready && !self.ready {
                    self.ready = true;
                    host.set_timer(host.now() + QUIET, 1);
                }
            }
        }

        fn wake(&mut self, _host: &mut dyn Host) {}

        fn command(&mut self, host: &mut dyn Host, command: Command) {
            match command {
                Command::Timer(1) => {
                    assert_eq!(
                        self.connections.load(Ordering::SeqCst),
                        0,
                        "the snapshot stays offline"
                    );
                    let url = format!("{}/", self.server);
                    self.browser(host, WEB, BrowserCommand::Open { url })
                        .expect("a web tab opens");
                    host.set_timer(host.now() + QUIET, 2);
                }
                Command::Timer(2) => {
                    assert_ne!(
                        self.connections.load(Ordering::SeqCst),
                        0,
                        "the listener sees a web tab"
                    );
                    host.quit();
                }
                Command::Timer(99) => panic!("timed out; the snapshot was ready: {}", self.ready),
                _ => {}
            }
        }
    }

    pub fn main() {
        let Some(mtm) = MainThreadMarker::new() else {
            println!("skip: not on the main thread");
            return;
        };
        if NSScreen::screens(mtm).is_empty() || !native_browser_available() {
            println!("skip: no window server or no WebKit");
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
        let server = format!("http://{}", listener.local_addr().expect("its address"));
        let connections = Arc::new(AtomicU32::new(0));
        let seen = Arc::clone(&connections);
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                drop(connection);
                seen.fetch_add(1, Ordering::SeqCst);
            }
        });
        run(Test {
            server,
            connections,
            window: None,
            ready: false,
        });
        println!("ok");
    }
}

#[cfg(target_os = "macos")]
fn main() {
    snapshot::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("skip: macOS only");
}
