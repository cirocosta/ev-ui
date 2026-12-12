#[cfg(any(
    target_os = "macos",
    test,
    all(target_os = "linux", feature = "linux-preview")
))]
mod app {
    use ev_ui::{Align, App, Id, Role, Sizing, Style, TextFieldState, TextFieldStyle, Ui};

    pub const PAGE: Id = Id::new("page");
    pub const INPUT: Id = Id::new("new-task");
    pub const LIST: Id = Id::new("tasks");

    #[derive(Default)]
    pub struct Todo {
        draft: TextFieldState,
        tasks: Vec<Task>,
    }

    struct Task {
        title: String,
        done: bool,
    }

    impl App for Todo {
        fn build(&mut self, ui: &mut Ui) {
            let theme = ui.theme();
            let (heading, body, accent, muted) =
                (theme.heading, theme.body, theme.accent, theme.caption.paint);
            let field = TextFieldStyle::from_theme(theme).single_line();
            let page = Style::column()
                .grow()
                .pad(24.0)
                .gap(12.0)
                .fill(theme.background);
            let list = Style::column().grow().gap(4.0);
            let row = Style::row()
                .size(Sizing::GROW, Sizing::Fixed(34.0))
                .align(Align::Start, Align::Center)
                .pad(8.0)
                .gap(10.0)
                .radius(6.0)
                .fill(theme.raised);

            ui.container(PAGE, &page, |ui| {
                ui.label(Id::new("title"), "To-do", &heading, false);
                if ui
                    .text_field(
                        INPUT,
                        &mut self.draft,
                        "New task. Press Enter to add.",
                        &field,
                    )
                    .submitted
                {
                    let title = self.draft.text().trim();
                    if !title.is_empty() {
                        self.tasks.push(Task {
                            title: title.into(),
                            done: false,
                        });
                        self.draft.clear();
                        // The field already built this frame. Paint its cleared value next.
                        ui.request_frame();
                    }
                }

                ui.scroll(LIST, &list, |ui| {
                    for (index, Task { title, done }) in self.tasks.iter_mut().enumerate() {
                        // The list only appends, so each index is a stable widget ID.
                        let id = Id::new("task").with(index as u64);
                        ui.clickable(id, Role::Button, title, &row, |ui, response| {
                            if response.clicks() % 2 == 1 {
                                *done = !*done;
                            }
                            let side = Sizing::Fixed(16.0);
                            let box_style = Style::row()
                                .size(side, side)
                                .align(Align::Center, Align::Center)
                                .radius(4.0)
                                .border(1.0, if *done { accent } else { muted });
                            ui.container(Id::new("box"), &box_style, |ui| {
                                if *done {
                                    let mark = ev_ui::draw::text::TextStyle {
                                        paint: accent,
                                        ..body
                                    };
                                    ui.label(Id::new("mark"), "✓", &mark, false);
                                }
                            });
                            let mut title_style = body;
                            title_style.strike = *done;
                            if *done {
                                title_style.paint = muted;
                            }
                            ui.label_truncated(Id::new("task-title"), title, &title_style);
                        });
                    }
                });
            });
        }
    }
}

#[cfg(all(target_os = "macos", not(test)))]
fn main() -> Result<(), String> {
    use ev_ui::{Context, WindowConfig};
    let mut window = WindowConfig::default();
    window.options.title = "To-do".into();
    window.options.size = (420.0, 300.0);
    window.run(|_| app::Todo::default(), Context::system_theme)
}

#[cfg(all(target_os = "linux", feature = "linux-preview", not(test)))]
#[path = "todo_list/linux.rs"]
mod linux;

#[cfg(all(target_os = "linux", feature = "linux-preview", not(test)))]
fn main() -> Result<(), String> {
    linux::run()
}

#[cfg(all(
    not(target_os = "macos"),
    not(all(target_os = "linux", feature = "linux-preview")),
    not(test)
))]
fn main() {
    eprintln!("run on macOS, or build with --features linux-preview on X11 Linux");
}
