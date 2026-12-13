//! Plain-text view of the same selection used by the inspector.

use super::{Kind, Profile, Unit, analysis::Analysis, presentation};
use std::fmt::Write;

impl Unit {
    pub fn label(self) -> &'static str {
        match self {
            Self::Time => "ns",
            Self::Bytes => "bytes",
            Self::Samples => "samples",
            Self::Count => "count",
        }
    }
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Points => "observations",
            Self::Intervals => "intervals",
            Self::Aggregate => "stacks",
        }
    }
}

impl Profile {
    pub fn primary(&self, timed: bool) -> usize {
        // Prefer a track with actual stacks. Keep the first of equally
        // populated tracks, typically the main thread of a sample report.
        self.tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| !timed || t.kind != Kind::Aggregate)
            .max_by_key(|(i, t)| (t.records.len(), t.marks.len(), std::cmp::Reverse(*i)))
            .map_or(0, |(i, _)| i)
    }

    pub fn summary(&self, current: usize, range: &std::ops::Range<u64>) -> String {
        let mut out = String::new();
        writeln!(
            out,
            "{}  |  {} tracks  |  {} symbols",
            self.source,
            self.tracks.len(),
            self.symbols.len()
        )
        .unwrap();
        for (index, track) in self.tracks.iter().enumerate() {
            let prefix = if current == index { '>' } else { ' ' };
            write!(
                out,
                "{prefix} {:3}   {}   {} {}   {} marks   {} {}",
                index + 1,
                plain(&track.name),
                track.records.len(),
                track.kind.label(),
                track.marks.len(),
                track.total,
                track.unit.label()
            )
            .unwrap();
            if track.kind == Kind::Points
                && let (Some(first), Some(last)) = (track.records.first(), track.records.last())
            {
                // a point occupies one selectable tick regardless of weight.
                write!(out, "   sample times [{}..{}) ns", first.at, last.at + 1).unwrap();
            }
            out.push('\n');
        }
        let t = &self.tracks[current];
        let report = Analysis::new(self, t, range);
        if t.kind != Kind::Aggregate {
            writeln!(
                out,
                "\nClock origin   {} ns    Recording   {} ns",
                self.origin, self.duration
            )
            .unwrap();
            writeln!(
                out,
                "Track {}   [{}..{}) ns   {} {}   marks {}   weight {} {}",
                current + 1,
                range.start,
                range.end,
                t.kind.label(),
                report.records.len(),
                t.marks_inside(range).len(),
                report.total(),
                t.unit.label()
            )
            .unwrap();
        }
        let scale = 100. / report.total().max(1) as f64;
        if t.kind == Kind::Points && t.unit == Unit::Time {
            writeln!(out, "Time is statistical sample weight.").unwrap();
        }
        if !report.hot().is_empty() {
            writeln!(
                out,
                "\nTrack {}  |  Bottom-up ({})",
                current + 1,
                t.unit.label()
            )
            .unwrap();
            writeln!(
                out,
                "{:>14}  {:>14}  {:>7}  Function",
                "Self", "Total", "Self %"
            )
            .unwrap();
            for &id in report.hot().iter().take(20) {
                let c = report.symbol(id);
                let s = self.symbol(id);
                writeln!(
                    out,
                    "{:14}  {:14}  {:6.2}%  {}  {}",
                    c.direct,
                    c.total,
                    c.direct as f64 * scale,
                    plain(&s.name),
                    plain(&s.detail)
                )
                .unwrap();
            }
        }
        if let Some(verdict) = self.presentation() {
            out.push('\n');
            out.push_str(&verdict);
        }
        for note in &self.notes {
            writeln!(out, "Note   {}", plain(note)).unwrap();
        }
        out
    }

    /// The Presentation section of a draw trace, for `--summary` and
    /// `--report` alike. None for a recording without draws.
    pub fn presentation(&self) -> Option<String> {
        if self.draws.is_empty() {
            return None;
        }
        let mut out = String::new();
        presentation::summary(&mut out, &self.draws);
        Some(out)
    }
}

// A symbol, file path or thread label may contain terminal control characters.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
