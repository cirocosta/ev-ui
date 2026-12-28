//! A complete window using only the ev-ui dependency.
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
))]
fn main() -> Result<(), String> {
    use ev_ui::{App, Context, Id, Style, Ui, WindowConfig};

    struct Toggle(bool);

    impl App for Toggle {
        fn build(&mut self, ui: &mut Ui) {
            let page = Style::column().grow().pad(16.0).fill(ui.theme().background);
            ui.container(Id::new("page"), &page, |ui| {
                let text = if self.0 { "On" } else { "Off" };
                if ui.button(Id::new("switch"), text).clicks() % 2 == 1 {
                    self.0 = !self.0;
                    ui.request_frame();
                }
            });
        }
    }

    let mut window = WindowConfig::default();
    window.options.title = "Toggle".into();
    #[cfg(target_os = "macos")]
    {
        window.run(|_| Toggle(false), Context::system_theme)
    }
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    // SAFETY: main runs on the initial thread. this example leaves all
    // Xlib, SDL video and GL access to the launcher from process startup.
    unsafe {
        window.run(|_| Toggle(false), Context::system_theme)
    }
}

#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
)))]
fn main() -> Result<(), &'static str> {
    Err("run on macOS, or enable linux-preview on X11")
}
