//! How the gallery's rows look: text styles, the palette slots the rows
//! use, and the two `Prepare` implementations that turn a row into a
//! height and a chunk. Both run on the pool's threads (and on the UI
//! thread within a budget), so they only read their row and the shared
//! text machinery.

use std::sync::Arc;

use ev_draw::color::{Paint, PaletteIndex, Rgba};
use ev_draw::geom::{Point, Rect, Size};
use ev_draw::instance::Instance;
use ev_draw::text::{Lines, ShapeCache, Shaper, StyleRun, TextStyle};
use ev_ui::LINK;
use ev_ui::slot;
use ev_ui::surface::{Prepare, PrepareCx, Prepared, Row};

use super::content::{self, FeedRow, Kind, Piece, SessionRow, Status};

/// Palette slots the gallery adds to the theme's.
pub mod slots {
    pub const CODE_BG: u8 = 16;
    pub const OK: u8 = 17;
    pub const WARN: u8 = 18;
    pub const ERR: u8 = 19;
    pub const IDLE: u8 = 20;
    pub const GROUP_BG: u8 = 21;
    pub const TOOL_BG: u8 = 22;
    /// The placeholder paint of a surface.
    pub const PLACEHOLDER: u8 = 255;
}

/// The slots' colors for a dark and a light palette: `(slot, rgba)`.
pub fn extra_colors(dark: bool) -> [(u8, u32); 8] {
    if dark {
        [
            (slots::CODE_BG, 0x14161aff),
            (slots::OK, 0x4cc38aff),
            (slots::WARN, 0xe5b567ff),
            (slots::ERR, 0xef6b6bff),
            (slots::IDLE, 0x6b727cff),
            (slots::GROUP_BG, 0x2a2d34ff),
            (slots::TOOL_BG, 0x23262bff),
            (slots::PLACEHOLDER, 0x808890ff),
        ]
    } else {
        [
            (slots::CODE_BG, 0xeceef2ff),
            (slots::OK, 0x1f9d63ff),
            (slots::WARN, 0xc98a14ff),
            (slots::ERR, 0xd33c3cff),
            (slots::IDLE, 0x9aa0a8ff),
            (slots::GROUP_BG, 0xe6e9eeff),
            (slots::TOOL_BG, 0xf0f2f5ff),
            (slots::PLACEHOLDER, 0x808890ff),
        ]
    }
}

/// Sets the gallery's extra slots in `palette`.
pub fn set_extras(palette: &mut ev_draw::color::Palette, dark: bool) {
    for (slot, rgba) in extra_colors(dark) {
        palette.set(PaletteIndex(slot), Rgba::hex(rgba));
    }
}

/// The text styles of the rows.
#[derive(Copy, Clone)]
pub struct Styles {
    pub body: TextStyle,
    pub bold: TextStyle,
    pub code: TextStyle,
    pub heading: TextStyle,
    pub mono: TextStyle,
    pub mono_bold: TextStyle,
    pub mono_dim: TextStyle,
    pub title: TextStyle,
    pub dim: TextStyle,
}

impl Styles {
    /// Styles for the fonts of `shaper`.
    pub fn new(shaper: &dyn Shaper) -> Styles {
        let regular = shaper.font("system-ui", 400, false);
        let semibold = shaper.font("system-ui", 600, false);
        let mono = shaper.font("ui-monospace", 400, false);
        let mono_bold = shaper.font("ui-monospace", 600, false);
        let style = |font, size: f32, line_height: f32, slot: u8| TextStyle {
            font,
            size,
            line_height,
            paint: Paint::indexed(slot),
            underline: false,
            strike: false,
            background: None,
        };
        let body = style(regular, 14.0, 20.0, slot::TEXT);
        Styles {
            body,
            bold: TextStyle {
                font: semibold,
                ..body
            },
            code: TextStyle {
                font: mono,
                size: 12.5,
                background: Some(Paint::indexed(slots::CODE_BG)),
                ..body
            },
            heading: style(semibold, 20.0, 26.0, slot::TEXT),
            mono: style(mono, 12.5, 18.0, slot::TEXT),
            mono_bold: style(mono_bold, 12.5, 18.0, slot::ACCENT),
            mono_dim: style(mono, 12.5, 18.0, slot::TEXT_DIM),
            title: style(semibold, 14.0, 20.0, slot::TEXT),
            dim: style(regular, 12.0, 16.0, slot::TEXT_DIM),
        }
    }
}

/// Shapes `runs` over `text` through the cache, breaks them for `width`
/// and puts them at `(x, y)`; returns the height of the lines.
fn put(
    cx: &mut PrepareCx<'_>,
    shapes: &ShapeCache,
    (text, runs): (&str, &[StyleRun]),
    at: Point,
    width: Option<f32>,
) -> f32 {
    let words = shapes.shape(cx.shaper, text, runs);
    let mut lines = Lines::default();
    words.wrap(width, &mut lines);
    let height = lines.size.h;
    cx.builder
        .text(at, &words, &Arc::new(lines), cx.shaper, cx.atlas, cx.scale);
    height
}

fn run(text: &str, style: TextStyle) -> StyleRun {
    StyleRun {
        len: u32::try_from(text.len()).unwrap_or(u32::MAX),
        style,
    }
}

/// Prepares the feed's rows.
pub struct FeedPrepare {
    pub styles: Styles,
    pub shapes: Arc<ShapeCache>,
}

thread_local! {
    /// The text and the style runs of the paragraph being prepared.
    static SCRATCH: std::cell::Cell<(String, Vec<StyleRun>)> =
        const { std::cell::Cell::new((String::new(), Vec::new())) };
}

const SIDE: f32 = 24.0;
const INDENT: f32 = 20.0;

impl FeedPrepare {
    fn paragraph(&self, row: &FeedRow, cx: &mut PrepareCx<'_>, x: f32) -> f32 {
        let words = if row.extra > 0 {
            row.extra
        } else {
            content::paragraph_words(row.seed)
        };
        // scratch buffers of the thread, so that building the text and its
        // runs allocates nothing once they have grown
        let mut scratch = SCRATCH.take();
        let (text, runs) = (&mut scratch.0, &mut scratch.1);
        text.clear();
        runs.clear();
        content::paragraph(row.seed, words, |piece, kind| {
            let style = match kind {
                Piece::Plain => self.styles.body,
                Piece::Bold => self.styles.bold,
                Piece::Code => self.styles.code,
            };
            text.push_str(piece);
            match runs.last_mut() {
                Some(last) if last.style == style => {
                    last.len += u32::try_from(piece.len()).unwrap_or(0);
                }
                _ => runs.push(run(piece, style)),
            }
        });
        let width = (cx.width - x - SIDE).max(80.0);
        let h = put(
            cx,
            &self.shapes,
            (text, runs),
            Point::new(x, 6.0),
            Some(width),
        );
        SCRATCH.set(scratch);
        h + 12.0
    }

    fn tool(&self, row: &FeedRow, cx: &mut PrepareCx<'_>, x: f32) -> f32 {
        let (tool, command, hint) = content::tool_line(row.seed);
        let text = format!("{tool}  {command}   {hint}");
        let runs = [
            run(&format!("{tool}  "), self.styles.mono_bold),
            run(&format!("{command}   "), self.styles.mono),
            run(&hint, self.styles.mono_dim),
        ];
        let bg = Rect::new(x - 8.0, 2.0, (cx.width - x - SIDE + 16.0).max(40.0), 26.0);
        cx.builder
            .back(Instance::quad(bg, Paint::indexed(slots::TOOL_BG)).radius(6.0));
        put(cx, &self.shapes, (&text, &runs), Point::new(x, 6.0), None);
        30.0
    }

    fn group(&self, row: &FeedRow, cx: &mut PrepareCx<'_>) -> f32 {
        let title = content::group_title(row.seed);
        let chevron = if row.extra == 1 {
            "\u{25B8}"
        } else {
            "\u{25BE}"
        };
        let label = if row.id == content::BIG_GROUP {
            "3,004 items"
        } else {
            "6 items"
        };
        let text = format!("{chevron}  {title}   {label}");
        let runs = [
            run(&format!("{chevron}  "), self.styles.bold),
            run(&format!("{title}   "), self.styles.bold),
            run(label, self.styles.dim),
        ];
        let rect = Rect::new(
            SIDE - 10.0,
            2.0,
            (cx.width - 2.0 * SIDE + 20.0).max(40.0),
            30.0,
        );
        cx.builder
            .back(Instance::quad(rect, Paint::indexed(slots::GROUP_BG)).radius(6.0));
        cx.builder.hit(rect, row.id | LINK);
        put(
            cx,
            &self.shapes,
            (&text, &runs),
            Point::new(SIDE, 8.0),
            None,
        );
        34.0
    }

    fn code(&self, row: &FeedRow, cx: &mut PrepareCx<'_>) -> f32 {
        let lines = content::code_lines(row.seed);
        let height = 12.0 + 18.0 * lines.len() as f32;
        let rect = Rect::new(
            SIDE - 8.0,
            4.0,
            (cx.width - 2.0 * SIDE + 16.0).max(40.0),
            height,
        );
        cx.builder
            .back(Instance::quad(rect, Paint::indexed(slots::CODE_BG)).radius(6.0));
        for (n, line) in lines.iter().enumerate() {
            let runs = [run(line, self.styles.mono)];
            put(
                cx,
                &self.shapes,
                (line, &runs),
                Point::new(SIDE + 4.0, 10.0 + 18.0 * n as f32),
                None,
            );
        }
        height + 12.0
    }
}

impl Prepare for FeedPrepare {
    type Row = FeedRow;

    fn estimate(&self, row: &FeedRow, width: f32) -> f32 {
        match row.kind {
            Kind::Heading => 50.0,
            Kind::Paragraph => {
                let words = content::paragraph_words(row.seed).max(row.extra);
                let per_line = (width / 7.5 / 6.5).max(4.0);
                (words as f32 / per_line).ceil().max(1.0) * 20.0 + 12.0
            }
            Kind::Tool => 30.0,
            Kind::Group => 34.0,
            Kind::Code => 12.0 + 18.0 * (3.0 + (row.seed % 12) as f32) + 12.0,
        }
    }

    fn prepare(&self, row: &FeedRow, cx: &mut PrepareCx<'_>) -> Prepared {
        let x = SIDE + INDENT * f32::from(row.depth());
        let height = match row.kind {
            Kind::Heading => {
                let text = content::heading(row.seed);
                let runs = [run(&text, self.styles.heading)];
                18.0 + put(
                    cx,
                    &self.shapes,
                    (&text, &runs),
                    Point::new(SIDE, 18.0),
                    None,
                ) + 6.0
            }
            Kind::Paragraph => self.paragraph(row, cx, x),
            Kind::Tool => self.tool(row, cx, x),
            Kind::Group => self.group(row, cx),
            Kind::Code => self.code(row, cx),
        };
        let height = height.ceil();
        let chunk = cx
            .builder
            .finish_at_scale(Size::new(cx.width, height), cx.arena, cx.scale);
        Prepared { height, chunk }
    }
}

/// Prepares the sidebar's rows: a dot, a title and a status line.
pub struct SessionPrepare {
    pub styles: Styles,
    pub shapes: Arc<ShapeCache>,
}

/// The height of a session row.
pub const SESSION_HEIGHT: f32 = 54.0;

impl Prepare for SessionPrepare {
    type Row = SessionRow;

    fn estimate(&self, _: &SessionRow, _: f32) -> f32 {
        SESSION_HEIGHT
    }

    fn prepare(&self, row: &SessionRow, cx: &mut PrepareCx<'_>) -> Prepared {
        let (title, status, line) = content::session(row.seed);
        let color = match status {
            Status::Running => slots::OK,
            Status::Waiting => slots::WARN,
            Status::Failed => slots::ERR,
            Status::Done => slots::IDLE,
        };
        let full = Rect::new(0.0, 0.0, cx.width, SESSION_HEIGHT);
        cx.builder.hit(full, row.id());
        cx.builder.back(
            Instance::quad(Rect::new(14.0, 14.0, 8.0, 8.0), Paint::indexed(color)).radius(4.0),
        );
        let runs = [run(&title, self.styles.title)];
        put(
            cx,
            &self.shapes,
            (&title, &runs),
            Point::new(34.0, 8.0),
            None,
        );
        let runs = [run(&line, self.styles.dim)];
        put(
            cx,
            &self.shapes,
            (&line, &runs),
            Point::new(34.0, 30.0),
            None,
        );
        let chunk = cx
            .builder
            .finish(Size::new(cx.width, SESSION_HEIGHT), cx.arena);
        Prepared {
            height: SESSION_HEIGHT,
            chunk,
        }
    }
}
