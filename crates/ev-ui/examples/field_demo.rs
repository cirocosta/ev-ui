//! A window with a multi-line composer and a single-line search field, and
//! the response of each printed under it. Run it with
//!
//! ```sh
//! cargo run --release -p ev-ui --example field_demo
//! cargo run --release -p ev-ui --example field_demo -- --auto --screenshot /tmp/ev-field.png
//! ```
//!
//! `--auto` needs no window server and no human. It types a scripted
//! sequence (typing, a newline, submit, a double click, a composition)
//! by feeding events to the driver through the scripted host, draws with
//! Metal into an offscreen texture with the real fonts, writes the final
//! frame to the path after `--screenshot` as a PNG, and exits.

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
mod demo {
    use ev_draw::color::Paint;
    use ev_draw::text::TextStyle;
    use ev_host::WindowOptions;
    use ev_ui::{
        App, Capture, Edges, Id, Sizing, Style, TextFieldResponse, TextFieldState, TextFieldStyle,
        Ui, slot,
    };

    const PAGE: Id = Id::new("page");
    pub const COMPOSER: Id = Id::new("composer");
    pub const SEARCH: Id = Id::new("search");
    pub const SHOT: u64 = 7;

    /// What a field's responses added up to.
    #[derive(Default)]
    struct Tally {
        changes: u32,
        submits: u32,
        escapes: u32,
    }

    impl Tally {
        fn add(&mut self, r: &TextFieldResponse) {
            self.changes += u32::from(r.changed);
            self.submits += u32::from(r.submitted);
            self.escapes += u32::from(r.escaped);
        }

        fn line(&self, r: &TextFieldResponse, state: &TextFieldState) -> String {
            let (a, h) = state.selection();
            format!(
                "focused {}   changed {}   submitted {}   escaped {}   |   {} changes, {} submits, {} escapes   |   {} bytes, selection {a}..{h}",
                yes(r.focused),
                yes(r.changed),
                yes(r.submitted),
                yes(r.escaped),
                self.changes,
                self.submits,
                self.escapes,
                state.text().len(),
            )
        }
    }

    fn yes(v: bool) -> &'static str {
        if v { "yes" } else { "no" }
    }

    pub struct Demo {
        composer: TextFieldState,
        search: TextFieldState,
        composer_tally: Tally,
        search_tally: Tally,
        composer_line: String,
        search_line: String,
        capture: bool,
        pub shot: Option<Capture>,
    }

    impl Demo {
        pub fn new() -> Self {
            Self {
                composer: TextFieldState::new(),
                search: TextFieldState::new(),
                composer_tally: Tally::default(),
                search_tally: Tally::default(),
                composer_line: String::new(),
                search_line: String::new(),
                capture: false,
                shot: None,
            }
        }

        /// Asks for the pixels of the next frame.
        #[cfg(target_os = "macos")]
        pub fn capture_next(&mut self) {
            self.capture = true;
        }
    }

    pub fn options() -> WindowOptions {
        WindowOptions {
            title: "ev-ui text field".into(),
            size: (640.0, 420.0),
            ..WindowOptions::default()
        }
    }

    fn label_style(base: &TextStyle) -> TextStyle {
        TextStyle {
            paint: Paint::indexed(slot::TEXT_DIM),
            ..*base
        }
    }

    impl App for Demo {
        fn build(&mut self, ui: &mut Ui) {
            let theme = ui.theme().clone();
            let multi = TextFieldStyle {
                min_lines: 2,
                max_lines: 6,
                ..TextFieldStyle::from_theme(&theme)
            };
            let single = TextFieldStyle::from_theme(&theme).single_line();
            let page = Style::column()
                .size(Sizing::GROW, Sizing::GROW)
                .padding(Edges::all(20.0))
                .gap(6.0)
                .fill(theme.background);
            let caption = label_style(&theme.caption);
            ui.container(PAGE, &page, |ui| {
                ui.label(Id::new("t1"), "Message", &theme.heading, false);
                let r = ui.text_field(
                    COMPOSER,
                    &mut self.composer,
                    "Write a message. Enter sends, Shift-Enter adds a line.",
                    &multi,
                );
                self.composer_tally.add(&r);
                self.composer_line = self.composer_tally.line(&r, &self.composer);
                ui.label(Id::new("s1"), &self.composer_line, &caption, true);
                ui.spacer(Sizing::Fixed(0.0), Sizing::Fixed(12.0));
                ui.label(Id::new("t2"), "Search", &theme.heading, false);
                let r = ui.text_field(SEARCH, &mut self.search, "Search sessions", &single);
                self.search_tally.add(&r);
                self.search_line = self.search_tally.line(&r, &self.search);
                ui.label(Id::new("s2"), &self.search_line, &caption, true);
            });
            if std::mem::take(&mut self.capture) {
                ui.capture(SHOT);
            }
        }

        fn captured(&mut self, _tag: u64, capture: &Capture) {
            self.shot = Some(Capture {
                width: capture.width,
                height: capture.height,
                bgra: capture.bgra.clone(),
            });
        }
    }

    #[cfg(target_os = "macos")]
    pub fn page_ids() -> (Id, Id) {
        (Id::within(PAGE, COMPOSER), Id::within(PAGE, SEARCH))
    }
}

#[cfg(target_os = "macos")]
fn write_png(path: &std::path::Path, capture: &ev_ui::Capture) -> std::io::Result<()> {
    use std::io::BufWriter;
    let file = std::fs::File::create(path)?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), capture.width, capture.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    // the pixels are BGRA with an opaque alpha
    let (pixels, _) = capture.bgra.as_chunks::<4>();
    let rgba: Vec<u8> = pixels
        .iter()
        .flat_map(|p| [p[2], p[1], p[0], 255])
        .collect();
    let mut writer = encoder.write_header().map_err(std::io::Error::other)?;
    writer
        .write_image_data(&rgba)
        .map_err(std::io::Error::other)
}

/// The scripted run: the real stack with an offscreen Metal target, driven
/// by the scripted host.
#[cfg(target_os = "macos")]
// one script, top to bottom
#[allow(clippy::too_many_lines)]
fn auto(shot: Option<std::path::PathBuf>) -> Result<(), String> {
    use std::sync::Arc;

    use ev_draw::arena::Arena;
    use ev_draw::atlas::Atlas;
    use ev_draw::metal::{MetalBlocks, MetalRenderer};
    use ev_draw::text::{CoreTextShaper, Shaper};
    use ev_host::{
        Button, Event, Key, KeyEvent, KeyState, Modifiers, Pointer, PointerKind, Script, TextEvent,
        Time,
    };
    use ev_ui::{Driver, MetalPresenter, Theme};

    let options = demo::options();
    let (w, h) = options.size;
    let scale = 2.0_f32;
    let device = MetalRenderer::system_device().ok_or("no Metal device")?;
    let blocks = Arc::new(MetalBlocks::new(device.clone()));
    let arena = Arena::new(blocks.clone(), 1 << 20);
    let atlas = Atlas::default();
    let shaper: Arc<dyn Shaper> = Arc::new(CoreTextShaper::new());
    let renderer = MetalRenderer::new(device.clone(), arena.clone(), blocks, atlas.clone())
        .map_err(|e| e.to_string())?;
    // device pixels of the offscreen target
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let presenter =
        MetalPresenter::offscreen(device, renderer, (w * scale) as usize, (h * scale) as usize)
            .map_err(|e| e.to_string())?;
    let theme = Theme::dark(&*shaper);
    let driver = Driver::new(
        demo::Demo::new(),
        presenter,
        shaper,
        atlas,
        arena,
        options,
        theme,
    );
    let mut script = Script::new(driver);
    let window = script.windows()[0];
    script.send(
        window,
        Event::Resized {
            size: (w, h),
            scale,
        },
    );

    let settle = |script: &mut Script<Driver<demo::Demo, MetalPresenter>>| {
        let mut frames = 0;
        while script.frame(window) && frames < 200 {
            frames += 1;
        }
    };
    let pointer = |kind, (x, y): (f32, f32), clicks| {
        Event::Pointer(Pointer {
            kind,
            position: (x, y),
            button: Some(Button::Left),
            clicks,
            modifiers: Modifiers::NONE,
            time: Time::default(),
        })
    };
    let key = |key, modifiers| {
        Event::Key(KeyEvent {
            state: KeyState::Down,
            key,
            modifiers,
            code: ev_host::code::UNKNOWN,
            repeat: false,
            text: None,
            time: Time::default(),
        })
    };
    let text = |s: &str| Event::Text(TextEvent::Commit(s.to_owned()), Time::default());
    let click = |script: &mut Script<Driver<demo::Demo, MetalPresenter>>, at, clicks| {
        script.send(window, pointer(PointerKind::Down, at, clicks));
        script.send(window, pointer(PointerKind::Up, at, clicks));
    };
    settle(&mut script);

    let (composer, search) = demo::page_ids();
    let rect = |script: &Script<Driver<demo::Demo, MetalPresenter>>, id| {
        script
            .handler()
            .geometry()
            .rect(id)
            .ok_or_else(|| "a field is not on screen".to_owned())
    };

    // the composer: typing, a newline, more text, submit
    let r = rect(&script, composer)?;
    click(&mut script, (r.x + 24.0, r.y + 14.0), 1);
    settle(&mut script);
    script.send(window, text("Hello team, the rollout finished"));
    script.send(window, key(Key::Enter, Modifiers::SHIFT));
    script.send(
        window,
        text("and the caf\u{e9} is open \u{1f600}. Here is a longer line that has to wrap at the width of the composer, which grows with it."),
    );
    settle(&mut script);
    script.send(window, key(Key::Enter, Modifiers::NONE));
    settle(&mut script);
    // a double click selects a word, and the field loses focus below
    let r = rect(&script, composer)?;
    click(&mut script, (r.x + 80.0, r.y + 14.0), 2);
    settle(&mut script);

    // the search field: text, then a composition
    let r = rect(&script, search)?;
    click(&mut script, (r.x + 24.0, r.y + 14.0), 1);
    settle(&mut script);
    script.send(window, text("launch "));
    settle(&mut script);
    script.send(
        window,
        Event::Text(
            TextEvent::Compose {
                text: "\u{304b}\u{3093}\u{3058}".to_owned(),
                selection: (3, 3),
                replacement: None,
            },
            Time::default(),
        ),
    );
    settle(&mut script);

    script.handler_mut().app_mut().capture_next();
    script.send(window, Event::Visibility(true));
    settle(&mut script);
    let capture = script
        .handler_mut()
        .app_mut()
        .shot
        .take()
        .ok_or("the presenter returned no pixels")?;
    match shot {
        Some(path) => {
            write_png(&path, &capture).map_err(|e| format!("{}: {e}", path.display()))?;
            println!(
                "field_demo: wrote {} ({} x {})",
                path.display(),
                capture.width,
                capture.height
            );
        }
        None => println!(
            "field_demo: drew {} x {} pixels (no --screenshot path)",
            capture.width, capture.height
        ),
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let shot = args
        .iter()
        .position(|a| a == "--screenshot")
        .and_then(|i| args.get(i + 1))
        .map(std::path::PathBuf::from);
    if args.iter().any(|a| a == "--auto") {
        if let Err(e) = auto(shot) {
            eprintln!("field_demo: {e}");
            std::process::exit(1);
        }
        return;
    }
    ev_ui::run(
        |_| demo::Demo::new(),
        demo::options(),
        |cx| ev_ui::Theme::dark(&*cx.shaper),
    )
}

#[cfg(all(target_os = "linux", feature = "linux-preview"))]
#[allow(unsafe_code)]
fn main() -> Result<(), String> {
    if std::env::args().len() != 1 {
        return Err("the scripted field demo requires offscreen Metal".into());
    }
    let window = ev_ui::WindowConfig {
        options: demo::options(),
        ..Default::default()
    };
    // SAFETY: main leaves Xlib, SDL video and GL to the launcher from startup.
    unsafe { window.run(|_| demo::Demo::new(), |cx| ev_ui::Theme::dark(&*cx.shaper)) }
}

#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
)))]
fn main() {
    eprintln!("run on macOS, or enable linux-preview on X11");
}
