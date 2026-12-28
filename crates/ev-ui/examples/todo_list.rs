#[cfg(any(
    target_os = "macos",
    test,
    all(target_os = "linux", feature = "linux-preview")
))]
mod app {
    use ev_ui::host::{Event, Key, KeyState};
    use ev_ui::{
        Align, App, Id, Role, Sizing, Style, Submit, TextFieldHook, TextFieldState, TextFieldStyle,
        Ui,
    };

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

    struct AddTask<'a>(&'a mut Vec<Task>);

    impl TextFieldHook for AddTask<'_> {
        fn event(&mut self, _: usize, event: &Event, draft: &mut TextFieldState) -> bool {
            let Event::Key(key) = event else {
                return false;
            };
            if key.key != Key::Enter || key.state != KeyState::Down || !key.modifiers.is_empty() {
                return false;
            }
            // Process Enter where it occurs, not once after the whole frame's input.
            if !key.repeat && draft.composition().is_none() {
                let title = draft.text().trim();
                if !title.is_empty() {
                    self.0.push(Task {
                        title: title.into(),
                        done: false,
                    });
                    draft.clear();
                }
            }
            true
        }
    }

    #[test]
    fn holding_enter_preserves_the_next_draft() {
        use ev_ui::host::KeyEvent;

        let mut todo = Todo::default();
        todo.draft.set_text("Next");
        let repeat = Event::Key(KeyEvent::new(KeyState::Down, Key::Enter).with_repeat());
        assert!(AddTask(&mut todo.tasks).event(0, &repeat, &mut todo.draft));
        assert!(todo.tasks.is_empty());
        assert_eq!(todo.draft.text(), "Next");
    }

    impl App for Todo {
        fn build(&mut self, ui: &mut Ui) {
            let theme = ui.theme();
            let (heading, body, accent, muted) =
                (theme.heading, theme.body, theme.accent, theme.caption.paint);
            let field = TextFieldStyle {
                submit: Submit::Never,
                ..TextFieldStyle::from_theme(theme).single_line()
            };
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
                ui.text_field_with_hook(
                    INPUT,
                    &mut self.draft,
                    "New task. Press Enter to add.",
                    &field,
                    &mut AddTask(&mut self.tasks),
                );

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

#[cfg(all(
    not(test),
    any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview")
    )
))]
fn main() -> Result<(), String> {
    use ev_ui::{Context, WindowConfig};
    let mut window = WindowConfig::default();
    window.options.title = "To-do".into();
    window.options.size = (420.0, 300.0);
    #[cfg(target_os = "macos")]
    {
        window.run(|_| app::Todo::default(), Context::system_theme)
    }
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    // SAFETY: main runs on the initial thread. this example leaves all
    // Xlib, SDL video and GL access to the launcher from process startup.
    unsafe {
        window.run(|_| app::Todo::default(), Context::system_theme)
    }
}

#[cfg(all(
    not(test),
    not(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-preview")
    ))
))]
fn main() -> Result<(), &'static str> {
    Err("run on macOS, or enable linux-preview on X11")
}
