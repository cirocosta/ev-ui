//! Markdown evidence from the inspector's selection.

use crate::profile::{Kind, Profile, Symbol, Track, Unit, analysis::Analysis};
use std::fmt::Write;
use std::ops::Range;

mod changes;
mod frames;
#[cfg(test)]
mod tests;

pub use frames::frames;

#[derive(Clone, Copy)]
pub struct Query<'a> {
    pub text: &'a str,
    pub unfiltered_records: usize,
    pub unfiltered_weight: u64,
}

#[derive(Clone, Copy)]
pub struct Selection<'a> {
    pub profile: &'a Profile,
    pub track: usize,
    pub range: &'a Range<u64>,
    pub analysis: &'a Analysis,
    pub image: Option<&'a str>,
    pub query: Option<Query<'a>>,
}

const MISMATCH: &str =
    "comparison needs the same track kind and weight unit, and the same event for perf";

/// a recorder can check the measurements before it knows the thread names.
pub fn baseline_candidates(
    before: &Profile,
    index: Option<usize>,
    matches: impl Fn(&Track) -> bool,
) -> Result<Vec<usize>, String> {
    let count = before.tracks.len();
    let indices = if let Some(i) = index {
        if i >= count {
            return Err(format!("--baseline-track must be in 1..={count}"));
        }
        i..i + 1
    } else {
        0..count
    };
    let candidates: Vec<_> = indices.filter(|&i| matches(&before.tracks[i])).collect();
    if candidates.is_empty() {
        return Err(MISMATCH.into());
    }
    Ok(candidates)
}

/// resolve a zero-based track index without guessing between compatible threads.
pub fn baseline(
    after: &Track,
    range: &Range<u64>,
    before: &Profile,
    index: Option<usize>,
    requested: Option<Range<u64>>,
) -> Result<(usize, Range<u64>), String> {
    let candidates = baseline_candidates(before, index, |t| t.compatible(after))?;
    let index = if let &[i] = candidates.as_slice() {
        i
    } else {
        let mut named = candidates
            .into_iter()
            .filter(|&i| before.tracks[i].name == after.name);
        let (Some(i), None) = (named.next(), named.next()) else {
            return Err("multiple compatible tracks, select --baseline-track N".into());
        };
        i
    };
    let explicit = requested.is_some();
    let window = before.window(&before.tracks[index], requested)?;
    if explicit && window != *range {
        return Err("--range-ms clips to different windows in the two recordings".into());
    }
    Ok((index, window))
}

// keep labels inside one code span, even in GitHub table cells.
fn literal(text: &str) -> String {
    if text.is_empty() {
        return "(empty)".into();
    }
    let mut out = String::from("`");
    for c in text.chars() {
        let bidi = matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        match c {
            '`' => out.push_str("\\x60"),
            '|' => out.push_str("\\|"),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() || bidi || matches!(c, '\u{2028}' | '\u{2029}') => {
                out.extend(c.escape_default());
            }
            c => out.push(c),
        }
    }
    out.push('`');
    out
}

fn label(symbol: &Symbol) -> String {
    let mut name = literal(&symbol.name);
    if !symbol.detail.is_empty() {
        write!(name, " ({})", literal(&symbol.detail)).unwrap();
    }
    name
}

fn share(n: u64, total: u64) -> String {
    if total == 0 {
        return "n/a".into();
    }
    if n > 0 && u128::from(n) * 10_000 < u128::from(total) {
        return "<0.01%".into();
    }
    format!("{:.2}%", 100. * n as f64 / total as f64)
}

fn screenshot(out: &mut String, image: Option<&str>, alt: &str) {
    if let Some(file @ ("profile.png" | "before.png")) = image {
        writeln!(out, "\n[![{alt}]({file})]({file})").unwrap();
    }
}

const PRIVACY: &str =
    "\nReview labels, notes and screenshots for sensitive information before sharing.\n";

pub fn stacks(
    after: Selection<'_>,
    before: Option<Selection<'_>>,
    alias: Option<(&str, &str)>,
) -> Result<String, String> {
    let track = &after.profile.tracks[after.track];
    let mut out = String::from("# Stack profile\n\n");
    let mut changes = String::new();
    if let Some(prior) = before {
        if !track.compatible(&prior.profile.tracks[prior.track]) {
            return Err(MISMATCH.into());
        }
        if let Some(lead) = changes::write(&mut changes, prior, after, alias)? {
            writeln!(out, "{lead}\n").unwrap();
        }
    } else if alias.is_some() {
        return Err("an image alias requires a comparison".into());
    }
    let unit = track.unit.label();
    let costs = after.analysis;
    if let Some(&first) = costs.hot().first() {
        let direct = costs.symbol(first).direct;
        writeln!(
            out,
            "{} accounts for **{}** of the current self weight ({direct} of {} {unit}).",
            label(after.profile.symbol(first)),
            share(direct, costs.total()),
            costs.total()
        )
        .unwrap();
        let top = costs.hot().len().min(5);
        if top > 1 {
            let sum = costs.hot()[..top]
                .iter()
                .map(|&i| costs.symbol(i).direct)
                .sum();
            writeln!(
                out,
                "The top {top} leaves account for **{}**.",
                share(sum, costs.total())
            )
            .unwrap();
        }
    } else {
        out.push_str("The selection contains no weighted stacks.\n");
    }
    presentation(&mut out, before, after);

    out.push_str("\n## Selection\n\n");
    if let Some(prior) = before {
        prior.describe(&mut out, "Before");
    }
    after.describe(&mut out, if before.is_some() { "After" } else { "Profile" });
    out.push_str(match (track.kind, track.unit) {
        (Kind::Points, Unit::Time) => {
            "\nTime is statistical sample weight. A system call can include waiting. Check callers before estimating what work you can avoid.\n"
        }
        (Kind::Points, _) => "\nEach point contributes its full weight at its timestamp.\n",
        (Kind::Intervals, _) => {
            "\nIntervals contribute only their overlap with the selected window.\n"
        }
        (Kind::Aggregate, _) => "\nThese stacks have weights but no timestamps.\n",
    });
    out.push_str("Self weight belongs to the leaf. Inclusive weight counts each symbol once per stack, even in recursion. Shares can overlap across callers.\n");

    out.push_str(&changes);
    after.hotspots(
        &mut out,
        if before.is_some() {
            "After"
        } else {
            "Hot spots"
        },
    );
    if let Some(prior) = before {
        prior.hotspots(&mut out, "Before");
    }
    out.push_str(PRIVACY);
    Ok(out)
}

// whether every due frame was shown on time comes first. the text is the
// one --summary prints, so the two cannot disagree.
fn presentation(out: &mut String, before: Option<Selection<'_>>, after: Selection<'_>) {
    let runs = [("Before", before), ("After", Some(after))];
    let verdicts: Vec<_> = runs
        .into_iter()
        .filter_map(|(run, selection)| Some((run, selection?.profile.presentation()?)))
        .collect();
    if verdicts.is_empty() {
        return;
    }
    out.push_str("\n## Presentation\n");
    for (run, verdict) in verdicts {
        if before.is_some() {
            write!(out, "\n**{run}**\n").unwrap();
        }
        write!(out, "\n```text\n{verdict}```\n").unwrap();
    }
}

impl Selection<'_> {
    fn describe(self, out: &mut String, run: &str) {
        let track = &self.profile.tracks[self.track];
        let costs = self.analysis;
        let unit = track.unit.label();
        write!(
            out,
            "- **{run}** · {} · track {} · {} · ",
            literal(self.profile.source),
            self.track + 1,
            literal(&track.name)
        )
        .unwrap();
        if track.kind != Kind::Aggregate {
            write!(out, "`[{}..{})` ns · ", self.range.start, self.range.end).unwrap();
        }
        let count = costs.records.len();
        let marks = costs.marks.len();
        let kind = track.kind.label();
        let kind = if count == 1 {
            kind.trim_end_matches('s')
        } else {
            kind
        };
        let marker = if marks == 1 { "mark" } else { "marks" };
        writeln!(
            out,
            "{count} {kind} · {marks} {marker} · **{} {unit}**",
            costs.total()
        )
        .unwrap();
        if let Some(query) = self.query {
            writeln!(
                out,
                "  - Stacks matching {} account for {} of {} records and {} of {} {unit} ({}).",
                literal(query.text),
                costs.records.len(),
                query.unfiltered_records,
                costs.total(),
                query.unfiltered_weight,
                share(costs.total(), query.unfiltered_weight)
            )
            .unwrap();
        }
    }

    fn hotspots(self, out: &mut String, title: &str) {
        let costs = self.analysis;
        let unit = self.profile.tracks[self.track].unit.label();
        writeln!(out, "\n## {title}\n").unwrap();
        if costs.hot().is_empty() {
            out.push_str("No self costs in this selection.\n");
        } else {
            writeln!(out, "| # | Function | Self ({unit}) | Self share | Inclusive ({unit}) | Inclusive share |").unwrap();
            out.push_str("| ---: | --- | ---: | ---: | ---: | ---: |\n");
            for (i, &id) in costs.hot().iter().take(10).enumerate() {
                let c = costs.symbol(id);
                writeln!(
                    out,
                    "| {} | {} | {} | {} | {} | {} |",
                    i + 1,
                    label(self.profile.symbol(id)),
                    c.direct,
                    share(c.direct, costs.total()),
                    c.total,
                    share(c.total, costs.total())
                )
                .unwrap();
            }
            out.push_str("\n### Heaviest paths to the top leaves\n\n");
            let mut paths = Vec::new();
            for (i, &id) in costs.hot().iter().take(5).enumerate() {
                costs.contributors(self.profile, id, &mut paths);
                let path = paths[0];
                write!(
                    out,
                    "{}. **{} of {} {unit}** · ",
                    i + 1,
                    costs.cost(path).direct,
                    costs.symbol(id).direct
                )
                .unwrap();
                let depth = usize::from(self.profile.node(path).unwrap().depth);
                let mut frames: Vec<_> = self
                    .profile
                    .callers(path)
                    .take(4)
                    .map(|f| literal(&self.profile.symbol(f).name))
                    .collect();
                if depth > frames.len() {
                    write!(out, "({} earlier calls) → ", depth - frames.len()).unwrap();
                }
                frames.reverse();
                writeln!(out, "{}", frames.join(" → ")).unwrap();
            }
        }
        for note in &self.profile.notes {
            writeln!(out, "\nImport note · {}", literal(note)).unwrap();
        }
        screenshot(out, self.image, &format!("{title} in the stack inspector"));
    }
}
