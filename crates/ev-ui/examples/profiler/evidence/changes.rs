//! compare shares without equating symbol IDs across recordings.

use super::{Selection, Symbol, label, literal, share};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt::Write;

struct Pair<'a> {
    symbol: &'a Symbol,
    weight: [u64; 2],
    seen: [bool; 2],
    ambiguous: bool,
}

// the importer separates the image and source location with a middle dot.
// keep the source, including its line number, as part of the identity.
fn detail(symbol: &Symbol) -> (&str, Option<&str>) {
    let text = &symbol.detail;
    text.split_once(" · ")
        .map_or((text, None), |(image, file)| (image, Some(file)))
}

fn check_alias(
    before: Selection<'_>,
    after: Selection<'_>,
    from: &str,
    to: &str,
) -> Result<(), String> {
    for (side, expected, other) in [(before, from, to), (after, to, from)] {
        let costs = side.analysis;
        let image = |id| detail(side.profile.symbol(id)).0;
        if expected.trim().is_empty()
            || expected.contains(" · ")
            || !costs.hot().iter().any(|&id| image(id) == expected)
        {
            return Err(
                "image alias needs exact before and after image names with self weight".into(),
            );
        }
        if costs.functions().iter().any(|&id| image(id) == other) {
            return Err("ambiguous image alias, both names occur in one selection".into());
        }
    }
    Ok(())
}

fn pair_symbols<'a>(
    before: Selection<'a>,
    after: Selection<'a>,
    alias: Option<(&'a str, &'a str)>,
) -> impl Iterator<Item = Pair<'a>> {
    let mut pairs = BTreeMap::new();
    for (i, side) in [before, after].iter().enumerate() {
        for &id in side.analysis.functions() {
            let symbol = side.profile.symbol(id);
            let (mut image, source) = detail(symbol);
            if i == 0
                && let Some((from, to)) = alias
                && image == from
            {
                image = to;
            }
            let key = (&symbol.name, image, source);
            let row = pairs.entry(key).or_insert(Pair {
                symbol,
                weight: [0; 2],
                seen: [false; 2],
                ambiguous: false,
            });
            // a caller with zero self weight can still share a demangled label.
            row.ambiguous |= row.seen[i];
            row.seen[i] = true;
            row.weight[i] += side.analysis.symbol(id).direct;
            row.symbol = symbol;
        }
    }
    pairs.into_values().filter(|row| row.weight != [0, 0])
}

pub(super) fn write(
    out: &mut String,
    before: Selection<'_>,
    after: Selection<'_>,
    alias: Option<(&str, &str)>,
) -> Result<Option<String>, String> {
    out.push_str("\n## Change in self share\n\n");
    if let Some((from, to)) = alias {
        check_alias(before, after, from, to)?;
        writeln!(
            out,
            "Image alias for comparison only · {} before → {} after.\n",
            literal(from),
            literal(to)
        )
        .unwrap();
    }
    let totals = [before.analysis.total(), after.analysis.total()];
    if totals.contains(&0) {
        out.push_str("A selection has no weight, so the change in share is undefined.\n");
        return Ok(None);
    }
    out.push_str("Changes use unrounded shares, after minus before in percentage points (pp). \
        Matching uses the exact displayed name and detail. Zero weight means no self cost in that selection. \
        A larger share alone cannot establish longer execution or a change in FPS.\n");
    // compare unsigned products before rounding to preserve the sign and
    // rank even near u64::MAX. all rows have the same denominator.
    let [old, new] = totals.map(u128::from);
    let mut changes = Vec::new();
    let mut collisions = 0;
    for row in pair_symbols(before, after, alias) {
        if row.ambiguous {
            collisions += 1;
            continue;
        }
        let [a, b] = row.weight.map(u128::from);
        let (left, right) = (a * new, b * old);
        if left != right {
            changes.push((right > left, left.abs_diff(right), row));
        }
    }
    if collisions != 0 {
        writeln!(out, "\n**Ambiguous labels excluded from changes** · {collisions}. The individual tables keep these symbols separate.").unwrap();
    }
    if changes.is_empty() {
        out.push_str("\nNo changes among unambiguous labels.\n");
        return Ok(None);
    }
    // stable sort keeps ties in name and detail order.
    changes.sort_by_key(|(_, magnitude, _)| Reverse(*magnitude));
    let delta = |up: bool, magnitude: u128| {
        let sign = if up { "+" } else { "-" };
        let pp = magnitude as f64 * 100. / (old * new) as f64;
        if pp < 0.005 {
            format!("{sign}{pp:.2e} pp")
        } else {
            format!("{sign}{pp:.2} pp")
        }
    };
    let (up, magnitude, first) = &changes[0];
    let lead = format!(
        "{} had the largest change in self share, from {} to {} (**{}**).",
        label(first.symbol),
        share(first.weight[0], totals[0]),
        share(first.weight[1], totals[1]),
        delta(*up, *magnitude)
    );
    let unit = after.profile.tracks[after.track].unit.label();
    for (increase, heading) in [(true, "Largest increases"), (false, "Largest decreases")] {
        let mut rows = changes
            .iter()
            .filter(|(up, _, _)| *up == increase)
            .take(5)
            .peekable();
        if rows.peek().is_none() {
            continue;
        }
        writeln!(out, "\n### {heading}\n").unwrap();
        writeln!(
            out,
            "| Function | Before ({unit}) | After ({unit}) | Change |"
        )
        .unwrap();
        out.push_str("| --- | ---: | ---: | ---: |\n");
        for (_, magnitude, row) in rows {
            let [a, b] = row.weight;
            writeln!(
                out,
                "| {} | {a} ({}) | {b} ({}) | {} |",
                label(row.symbol),
                share(a, totals[0]),
                share(b, totals[1]),
                delta(increase, *magnitude)
            )
            .unwrap();
        }
    }
    Ok(Some(lead))
}
