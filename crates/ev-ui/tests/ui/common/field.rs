//! A window with one text field (and, on request, a button below it),
//! for the `text_field_*` tests.
//!
//! The fixed-metrics shaper gives the field exact numbers. The text is 10
//! px, so a narrow character is 6 px wide and a wide one (CJK, emoji) is
//! 12 px; a line is 14 px tall. The window is 300 px wide, the field has 4
//! px of padding and no border, so the text starts at (4, 4) and a field
//! of one line is 22 px tall.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use ev_draw::color::Paint;
use ev_draw::text::{FontId, TextStyle};
use ev_host::{Event, Key, Modifiers, code};
use ev_ui::{
    Edges, Id, KeyPress, Role, Sizing, Style, Submit, TextFieldResponse, TextFieldState,
    TextFieldStyle, Ui,
};

use super::Rig;
use super::events::{
    key_char, key_coded, key_down, key_down_with, pointer_down_n, pointer_move, pointer_up_n,
    pointer_with, text_commit,
};

pub const FIELD: Id = Id::new("field");
pub const BUTTON: Id = Id::new("button");
pub const PAD: f32 = 4.0;
pub const CHAR: f32 = 6.0;
pub const LINE: f32 = 14.0;
pub const SHIFT: Modifiers = Modifiers::SHIFT;
pub const ALT: Modifiers = Modifiers::ALT;
pub const META: Modifiers = Modifiers::META;
pub const CTRL: Modifiers = Modifiers::CTRL;
pub const NONE: Modifiers = Modifiers::NONE;

pub fn text_style(paint: u8) -> TextStyle {
    TextStyle {
        font: FontId(0),
        size: 10.0,
        line_height: LINE,
        paint: Paint::indexed(paint),
        underline: false,
        strike: false,
        background: None,
    }
}

/// A multi-line field of one to four lines.
pub fn style() -> TextFieldStyle {
    TextFieldStyle {
        text: text_style(3),
        placeholder: text_style(4),
        min_lines: 1,
        max_lines: 4,
        padding: Edges::all(PAD),
        fill: Some(Paint::indexed(1)),
        border: None,
        radius: 0.0,
        focus_border: None,
        selection: Paint::Indexed {
            index: ev_draw::color::PaletteIndex(5),
            alpha: 90,
        },
        caret: Paint::indexed(3),
        single_line: false,
        submit: Submit::Enter,
        wants_tabs: false,
    }
}

pub fn single_style() -> TextFieldStyle {
    TextFieldStyle {
        single_line: true,
        min_lines: 1,
        max_lines: 1,
        ..style()
    }
}

/// What the build saw of the frame.
#[derive(Default)]
pub struct Seen {
    pub response: Option<TextFieldResponse>,
    /// Every key of `Input::keys` as read right after the field call, in
    /// the frames so far.
    pub keys: Vec<KeyPress>,
    pub frames: u32,
    /// What `Ui::clipboard_get` said in the last frame.
    pub clipboard: Option<String>,
}

/// The selection and caret rectangles of the last frame drawn, in window
/// coordinates.
#[derive(Default)]
pub struct Drawn {
    pub selection: Vec<[f32; 4]>,
    pub caret: Vec<[f32; 4]>,
    /// The clip of each caret's slot, in window coordinates.
    pub caret_clips: Vec<[f32; 4]>,
    /// The bordered instances above the tree: focus rings.
    pub rings: usize,
}

pub struct Field {
    pub rig: Rig,
    pub state: Rc<RefCell<TextFieldState>>,
    pub seen: Rc<RefCell<Seen>>,
    pub drawn: Rc<RefCell<Drawn>>,
}

impl Field {
    pub fn new() -> Field {
        Field::with(style(), 1.0, false)
    }

    pub fn single() -> Field {
        Field::with(single_style(), 1.0, false)
    }

    /// A window of 300 x 400 logical pixels at `scale`.
    pub fn with(style: TextFieldStyle, scale: f32, button: bool) -> Field {
        let state = Rc::new(RefCell::new(TextFieldState::new()));
        let seen = Rc::new(RefCell::new(Seen::default()));
        let (st, sn) = (state.clone(), seen.clone());
        let drawn = Rc::new(RefCell::new(Drawn::default()));
        let (selection, caret) = (style.selection, style.caret);
        let mut rig = Rig::new(300.0, 400.0, scale, move |ui: &mut Ui| {
            let r = ui.text_field(FIELD, &mut st.borrow_mut(), "Message", &style);
            let mut s = sn.borrow_mut();
            s.response = Some(r);
            s.keys.extend(ui.input().keys.iter().copied());
            s.frames += 1;
            s.clipboard = ui.clipboard_get().map(str::to_owned);
            if button {
                let size = Style::row().size(Sizing::Fixed(80.0), Sizing::Fixed(30.0));
                ui.clickable(BUTTON, Role::Button, "go", &size, |_, _| {});
            }
        });
        let sink = drawn.clone();
        rig.app().paint = Some(Box::new(move |cx| {
            let frame = cx.frame();
            let place = |i: &ev_draw::instance::Instance, slot: ev_draw::frame::SlotId| {
                let o = frame.slots()[slot.0 as usize].offset;
                [i.rect[0] + o[0], i.rect[1] + o[1], i.rect[2], i.rect[3]]
            };
            let mut d = sink.borrow_mut();
            d.selection.clear();
            d.selection.extend(
                frame
                    .mid_instances()
                    .iter()
                    .filter(|(i, _)| i.fill_paint() == selection)
                    .map(|(i, s)| place(i, *s)),
            );
            d.rings = frame
                .over_instances()
                .iter()
                .filter(|(i, _)| i.border_width() > 0.0)
                .count();
            d.caret.clear();
            d.caret.extend(
                frame
                    .over_instances()
                    .iter()
                    .filter(|(i, _)| i.fill_paint() == caret)
                    .map(|(i, s)| place(i, *s)),
            );
            d.caret_clips.clear();
            d.caret_clips.extend(
                frame
                    .over_instances()
                    .iter()
                    .filter(|(i, _)| i.fill_paint() == caret)
                    .map(|(_, s)| frame.slots()[s.0 as usize].clip),
            );
        }));
        Field {
            rig,
            state,
            seen,
            drawn,
        }
    }

    /// Sends the event and draws the frames it asks for.
    pub fn send(&mut self, event: Event) {
        self.rig.send(event);
        self.rig.settle();
    }

    pub fn key(&mut self, key: Key) {
        self.send(key_down(key));
    }

    pub fn key_with(&mut self, key: Key, modifiers: Modifiers) {
        self.send(key_down_with(key, modifiers));
    }

    /// A letter shortcut such as Cmd-A.
    pub fn shortcut(&mut self, c: char, modifiers: Modifiers) {
        self.send(key_char(c, modifiers));
    }

    /// A shortcut on a layout whose character is not Latin.
    pub fn shortcut_coded(&mut self, c: char, code: u16, modifiers: Modifiers) {
        self.send(key_coded(c, code, modifiers));
    }

    /// Types `text` as the input method commits it.
    pub fn type_text(&mut self, text: &str) {
        self.send(text_commit(text));
    }

    pub fn advance(&mut self, span: Duration) {
        self.rig.script.advance(span);
        self.rig.settle();
    }

    /// Clicks into the field at its text coordinates (the text starts at
    /// (4, 4)), once.
    pub fn click_at(&mut self, x: f32, y: f32) {
        self.send(pointer_move(x, y));
        self.send(pointer_down_n(x, y, 1));
        self.send(pointer_up_n(x, y, 1));
    }

    /// A click inside the field: focuses it.
    pub fn focus(&mut self) {
        self.click_at(PAD + 1.0, PAD + 1.0);
    }

    /// The window x of the caret before character `n` of a line of narrow
    /// characters.
    pub fn x_of(n: usize) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let x = PAD + CHAR * n as f32;
        x
    }

    /// The window y of the middle of visual line `n`.
    pub fn y_of(n: usize) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let y = PAD + LINE * n as f32 + LINE / 2.0;
        y
    }

    pub fn press_at(&mut self, x: f32, y: f32, clicks: u8, modifiers: Modifiers) {
        self.send(pointer_with(
            ev_host::PointerKind::Down,
            x,
            y,
            clicks,
            modifiers,
        ));
        self.send(pointer_with(
            ev_host::PointerKind::Up,
            x,
            y,
            clicks,
            modifiers,
        ));
    }

    pub fn text(&self) -> String {
        self.state.borrow().text().to_owned()
    }

    pub fn selection(&self) -> (usize, usize) {
        self.state.borrow().selection()
    }

    /// Sets the text and the selection, keeping focus.
    pub fn set(&mut self, text: &str, anchor: usize, head: usize) {
        {
            let mut s = self.state.borrow_mut();
            s.set_text(text);
            s.select(anchor, head);
        }
        self.send(Event::Visibility(true));
    }

    /// How many events `App::event` has been given so far.
    pub fn app_events(&mut self) -> usize {
        self.rig.app().events.len()
    }

    pub fn response(&self) -> TextFieldResponse {
        self.seen.borrow().response.expect("a frame was built")
    }

    pub fn rect(&self) -> ev_draw::geom::Rect {
        self.rig.rect(FIELD).expect("the field is on screen")
    }

    /// The text of the window's input method, if the field published any.
    pub fn text_input(&self) -> Option<ev_host::TextInput> {
        self.rig
            .script
            .window(self.rig.window)
            .and_then(|w| w.text_input().cloned())
    }
}

/// Some shorthand for the codes of letter keys.
pub const CODE_A: u16 = code::A;
