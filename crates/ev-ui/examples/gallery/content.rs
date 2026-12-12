//! Synthetic content for the gallery: a feed of 300,000 rows of mixed
//! kinds and a list of 50,000 sessions. Rows are a pure function of their
//! index and a salt, so a snapshot stores no row: it holds a length, the
//! rows appended by streaming, and the revision of the folds.

use std::sync::Arc;

use ev_ui::surface::{Change, Row, RowList};

/// Rows of a generated feed.
pub const FEED_ROWS: u64 = 300_000;
/// Rows of the session list.
pub const SESSIONS: u64 = 50_000;
/// The group with the most children: its header is the row before
/// `BIG_START`.
pub const BIG_START: u64 = 150_000;
/// How many children the big group has: it ends where a depth-0 row of
/// the pattern starts.
pub const BIG_LEN: u64 = 3004;

/// What a feed row shows.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A title.
    Heading,
    /// Wrapped prose with bold and code spans.
    Paragraph,
    /// A monospace tool call with a muted hint.
    Tool,
    /// A foldable header; its children are the deeper rows after it.
    Group,
    /// A code block with a background.
    Code,
}

/// A feed row. Its text is made from `seed` when it is prepared.
#[derive(Copy, Clone, Debug)]
pub struct FeedRow {
    pub id: u64,
    pub rev: u32,
    pub depth: u8,
    pub kind: Kind,
    pub seed: u64,
    /// Words of a streamed paragraph, or 1 for a folded group.
    pub extra: u32,
}

impl Row for FeedRow {
    fn id(&self) -> u64 {
        self.id
    }

    fn rev(&self) -> u32 {
        self.rev
    }

    fn depth(&self) -> u8 {
        self.depth
    }
}

/// The 16-row pattern of a generated feed: kind and depth by `index % 16`.
const PATTERN: [(Kind, u8); 16] = [
    (Kind::Heading, 0),
    (Kind::Paragraph, 0),
    (Kind::Paragraph, 0),
    (Kind::Tool, 0),
    (Kind::Tool, 0),
    (Kind::Group, 0),
    (Kind::Tool, 1),
    (Kind::Paragraph, 1),
    (Kind::Tool, 1),
    (Kind::Tool, 1),
    (Kind::Paragraph, 1),
    (Kind::Tool, 1),
    (Kind::Code, 0),
    (Kind::Paragraph, 0),
    (Kind::Tool, 0),
    (Kind::Paragraph, 0),
];

/// A well-mixed 64-bit hash.
pub fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Kind and depth of the generated row at `index`.
fn shape_of(index: u64, seed: u64) -> (Kind, u8) {
    if index + 1 == BIG_START {
        (Kind::Group, 0)
    } else if (BIG_START..BIG_START + BIG_LEN).contains(&index) {
        let kind = if seed.is_multiple_of(4) {
            Kind::Paragraph
        } else {
            Kind::Tool
        };
        (kind, 1)
    } else {
        PATTERN[(index % 16) as usize]
    }
}

/// The id of the big group's header.
pub const BIG_GROUP: u64 = BIG_START;

struct FeedData {
    salt: u64,
    generated: u64,
    /// Words of each streamed paragraph, in order.
    streamed: Vec<u32>,
    /// Toggle counts of the folds the reader changed, by row id; odd is
    /// folded.
    folds: Vec<(u64, u32)>,
}

/// A snapshot of a feed. Cloning is one pointer.
#[derive(Clone)]
pub struct Feed(Arc<FeedData>);

impl Feed {
    /// A generated feed; `salt` makes another one.
    pub fn new(salt: u64) -> Feed {
        Feed(Arc::new(FeedData {
            salt,
            generated: FEED_ROWS,
            streamed: Vec::new(),
            folds: Vec::new(),
        }))
    }

    /// Whether `other` is the same snapshot.
    pub fn same(&self, other: &Feed) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    fn folds_of(&self, id: u64) -> u32 {
        self.0
            .folds
            .iter()
            .find(|(f, _)| *f == id)
            .map_or(0, |&(_, n)| n)
    }

    /// Whether the group `id` is folded in this snapshot.
    pub fn is_folded(&self, id: u64) -> bool {
        self.folds_of(id) % 2 == 1
    }

    /// The snapshot with the fold of `id` toggled, and its change.
    pub fn toggled(&self, id: u64) -> (Feed, Vec<Change>) {
        let mut folds = self.0.folds.clone();
        match folds.iter_mut().find(|(f, _)| *f == id) {
            Some((_, n)) => *n += 1,
            None => folds.push((id, 1)),
        }
        let at = usize::try_from(id - 1).unwrap_or(0);
        let next = Feed(Arc::new(FeedData {
            salt: self.0.salt,
            generated: self.0.generated,
            streamed: self.0.streamed.clone(),
            folds,
        }));
        (
            next,
            vec![Change {
                old: at..at + 1,
                new: at..at + 1,
            }],
        )
    }

    /// The snapshot after one streaming tick: the last streamed row grows
    /// by `grow` words, and a new row of `words` words follows it when
    /// `words` is given (or when nothing streamed yet).
    pub fn streamed(&self, grow: u32, words: Option<u32>) -> (Feed, Vec<Change>) {
        let before = self.len();
        let mut streamed = self.0.streamed.clone();
        let mut changes = Vec::new();
        if let Some(last) = streamed.last_mut() {
            *last += grow;
            changes.push(Change {
                old: before - 1..before,
                new: before - 1..before,
            });
        }
        if let Some(words) = words.or_else(|| streamed.is_empty().then_some(grow)) {
            streamed.push(words);
            changes.push(Change {
                old: before..before,
                new: before..before + 1,
            });
        }
        let next = Feed(Arc::new(FeedData {
            salt: self.0.salt,
            generated: self.0.generated,
            streamed,
            folds: self.0.folds.clone(),
        }));
        (next, changes)
    }

    /// The change that installs the first snapshot.
    pub fn everything(&self) -> Vec<Change> {
        vec![Change {
            old: 0..0,
            new: 0..self.len(),
        }]
    }
}

impl RowList for Feed {
    type Row = FeedRow;

    fn len(&self) -> usize {
        usize::try_from(self.0.generated).unwrap_or(0) + self.0.streamed.len()
    }

    fn get(&self, index: usize) -> Option<FeedRow> {
        let i = index as u64;
        let d = &*self.0;
        if i < d.generated {
            let seed = mix(d.salt ^ mix(i));
            let (kind, depth) = shape_of(i, seed);
            let folds = if kind == Kind::Group {
                self.folds_of(i + 1)
            } else {
                0
            };
            Some(FeedRow {
                id: i + 1,
                rev: folds,
                depth,
                kind,
                seed,
                extra: folds % 2,
            })
        } else {
            let words = *d.streamed.get(usize::try_from(i - d.generated).ok()?)?;
            Some(FeedRow {
                id: i + 1,
                rev: words,
                depth: 0,
                kind: Kind::Paragraph,
                seed: mix(d.salt ^ mix(i)),
                extra: words,
            })
        }
    }
}

/// A session of the sidebar.
#[derive(Copy, Clone, Debug)]
pub struct SessionRow {
    pub id: u64,
    pub seed: u64,
}

impl Row for SessionRow {
    fn id(&self) -> u64 {
        self.id
    }

    fn rev(&self) -> u32 {
        0
    }

    fn depth(&self) -> u8 {
        0
    }
}

/// The 50,000 sessions.
#[derive(Clone)]
pub struct Sessions;

impl Sessions {
    /// The change that installs the list.
    pub fn everything(&self) -> Vec<Change> {
        vec![Change {
            old: 0..0,
            new: 0..self.len(),
        }]
    }
}

impl RowList for Sessions {
    type Row = SessionRow;

    fn len(&self) -> usize {
        SESSIONS as usize
    }

    fn get(&self, index: usize) -> Option<SessionRow> {
        let i = index as u64;
        (i < SESSIONS).then(|| SessionRow {
            id: i + 1,
            seed: mix(0x5E55 ^ i),
        })
    }
}

const WORDS: [&str; 64] = [
    "the",
    "session",
    "model",
    "stream",
    "tool",
    "call",
    "returns",
    "a",
    "result",
    "with",
    "error",
    "when",
    "file",
    "is",
    "missing",
    "and",
    "we",
    "retry",
    "after",
    "backoff",
    "viewer",
    "renders",
    "rows",
    "from",
    "snapshot",
    "while",
    "prepare",
    "builds",
    "chunks",
    "on",
    "worker",
    "threads",
    "so",
    "scrolling",
    "stays",
    "smooth",
    "at",
    "high",
    "refresh",
    "rate",
    "even",
    "for",
    "long",
    "transcripts",
    "containing",
    "diffs",
    "logs",
    "plans",
    "approval",
    "needed",
    "before",
    "running",
    "shell",
    "command",
    "inside",
    "workspace",
    "folder",
    "context",
    "window",
    "token",
    "budget",
    "summary",
    "of",
    "changes",
];

const CRATES: [&str; 8] = [
    "ev-ui",
    "ev-draw",
    "ev-host",
    "ev-live",
    "ev-protocol",
    "ev-server",
    "ev-store",
    "ev-tools",
];

const VERBS: [&str; 8] = [
    "Fix", "Refactor", "Document", "Profile", "Port", "Review", "Trim", "Split",
];

const TOOLS: [&str; 6] = ["bash", "read", "edit", "grep", "write", "fetch"];

const NOUNS: [&str; 8] = [
    "layout pass",
    "text cache",
    "scroll anchor",
    "retry loop",
    "wake path",
    "fold state",
    "atlas epoch",
    "frame clock",
];

/// A word chosen by `seed`.
pub fn word(seed: u64) -> &'static str {
    WORDS[(seed % 64) as usize]
}

/// How the pieces of a paragraph are styled.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Piece {
    Plain,
    Bold,
    Code,
}

/// Words of a paragraph made from `seed`: `count` of them, a few in bold
/// and in code. Calls `emit(text, piece)` for each, spaces included.
pub fn paragraph(seed: u64, count: u32, mut emit: impl FnMut(&str, Piece)) {
    let mut s = seed;
    for n in 0..count {
        s = mix(s);
        let piece = match s % 16 {
            0 | 1 => Piece::Bold,
            2 | 3 => Piece::Code,
            _ => Piece::Plain,
        };
        emit(word(s >> 8), piece);
        if n + 1 < count {
            emit(" ", Piece::Plain);
        }
    }
}

/// How many words a generated paragraph has: one to eight lines at
/// typical widths.
pub fn paragraph_words(seed: u64) -> u32 {
    6 + u32::try_from(seed % 150).unwrap_or(0)
}

/// The tool, the command and the hint of a tool line.
pub fn tool_line(seed: u64) -> (&'static str, String, String) {
    let tool = TOOLS[(seed % 6) as usize];
    let krate = CRATES[((seed >> 8) % 8) as usize];
    let command = match tool {
        "bash" => format!("cargo test -p {krate} --all-features"),
        "read" => format!("crates/{krate}/src/lib.rs"),
        "edit" => format!("crates/{krate}/src/{}.rs", word(seed >> 16)),
        "grep" => format!("\"{}\" crates/{krate}", word(seed >> 16)),
        "write" => format!("crates/{krate}/tests/{}.rs", word(seed >> 20)),
        _ => format!("https://docs.rs/{krate}"),
    };
    let hint = format!(
        "{} ms, {} lines",
        5 + (seed >> 24) % 900,
        1 + (seed >> 32) % 400
    );
    (tool, command, hint)
}

/// The lines of a code block: three to fourteen.
pub fn code_lines(seed: u64) -> Vec<String> {
    let count = 3 + (seed % 12) as usize;
    (0..count)
        .map(|n| {
            let s = mix(seed ^ n as u64);
            // nesting rises and falls by one step, like code does
            let indent = "    ".repeat(((n as u64 + (seed & 1)) % 3 / 2 + (n as u64 % 2)) as usize);
            format!(
                "{indent}let {} = {}({}, {});",
                word(s >> 4),
                word(s >> 12),
                word(s >> 20),
                s % 100
            )
        })
        .collect()
}

/// A group's title.
pub fn group_title(seed: u64) -> String {
    format!(
        "{} the {}",
        VERBS[(seed % 8) as usize],
        NOUNS[((seed >> 8) % 8) as usize]
    )
}

/// A heading's text.
pub fn heading(seed: u64) -> String {
    format!(
        "{} in {}",
        NOUNS[(seed % 8) as usize],
        CRATES[((seed >> 8) % 8) as usize]
    )
}

/// What a session's dot shows.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Status {
    Running,
    Waiting,
    Done,
    Failed,
}

/// A session's title, status and status line.
pub fn session(seed: u64) -> (String, Status, String) {
    let title = format!(
        "{} the {} in {}",
        VERBS[(seed % 8) as usize],
        NOUNS[((seed >> 8) % 8) as usize],
        CRATES[((seed >> 16) % 8) as usize]
    );
    let (status, label) = match (seed >> 24) % 8 {
        0 | 1 => (Status::Running, "running"),
        2 => (Status::Waiting, "waiting for approval"),
        3 => (Status::Failed, "failed"),
        _ => (Status::Done, "done"),
    };
    let line = format!(
        "{label}  {} calls  {} min",
        1 + (seed >> 32) % 90,
        1 + (seed >> 40) % 600
    );
    (title, status, line)
}
