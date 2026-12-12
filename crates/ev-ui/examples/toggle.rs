//! A complete window using only the ev-ui dependency.
#[cfg(target_os = "macos")]
fn main() {
    use ev_ui::{App, Context, EventCx, Id, Style, Ui, WindowConfig, host::Command};

    struct Toggle(bool);

    impl App for Toggle {
        fn build(&mut self, ui: &mut Ui) {
            let page = Style::column().grow().pad(16.0).fill(ui.theme().background);
            ui.container(Id::new("page"), &page, |ui| {
                let text = if self.0 { "On" } else { "Off" };
                if ui.button(Id::new("switch"), text).clicked() {
                    self.0 = !self.0;
                    ui.request_frame();
                }
            });
        }

        fn command(&mut self, cx: &mut EventCx, command: Command) {
            if command == Command::QuitRequested {
                cx.host().quit();
            }
        }
    }

    let mut window = WindowConfig::default();
    window.options.title = "Toggle".into();
    window.run(|_| Toggle(false), Context::system_theme)
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the native window requires macOS and Metal");
}
