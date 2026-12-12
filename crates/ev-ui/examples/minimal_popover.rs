#[cfg(any(target_os = "macos", test))]
use ev_ui::{Anchor, App, Id, Sizing, Style, Ui};

#[cfg(any(target_os = "macos", test))]
const OPEN: Id = Id::new("open");
#[cfg(any(target_os = "macos", test))]
const POPOVER: Id = Id::new("popover");

#[cfg(any(target_os = "macos", test))]
struct Demo(bool);

#[cfg(any(target_os = "macos", test))]
impl App for Demo {
    fn build(&mut self, ui: &mut Ui) {
        let (body, background, accent, raised) = {
            let t = ui.theme();
            (t.body, t.background, t.accent, t.raised)
        };
        let page = Style::column().grow().pad(16.0).gap(12.0).fill(background);
        ui.container(Id::new("page"), &page, |ui| {
            ui.label(Id::new("hello"), "Hello, EV UI", &body, false);

            let side = Sizing::Fixed(32.0);
            let square = Style::column().size(side, side).radius(6.0).fill(accent);
            ui.container(Id::new("square"), &square, |_| {});

            if ui.dismissed(POPOVER) {
                self.0 = false;
            }
            if ui.button(OPEN, "Open popover").clicks() != 0 {
                self.0 = true;
            }
            if self.0 {
                let panel = Style::column().pad(12.0).radius(8.0).fill(raised);
                ui.modal(POPOVER, Anchor::below(OPEN), &panel, |ui| {
                    ui.label(Id::new("message"), "Hello from the popover", &body, false);
                });
            }
        });
    }
}

#[cfg(all(target_os = "macos", not(test)))]
fn main() -> Result<(), String> {
    use ev_ui::{Context, WindowConfig};
    let mut window = WindowConfig::default();
    window.options.title = "EV UI demo".into();
    window.options.size = (320.0, 220.0);
    window.run(|_| Demo(false), Context::system_theme)
}

#[cfg(all(not(target_os = "macos"), not(test)))]
fn main() {
    eprintln!("the native window requires macOS and Metal");
}
