//! The recorded baseline file.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::stats::Stats;

/// The recorded baseline file (`perf/desk-baseline.json`):
/// `{ "note": String, "cases": { name: Stats } }`. Keys are sorted and
/// the file ends in a newline, so diffs stay small.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Baseline {
    pub note: String,
    pub cases: BTreeMap<String, Stats>,
}

impl Baseline {
    /// Reads the file; a missing file is an empty baseline.
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|e| format!("baseline {}: {e}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("baseline {}: {e}", path.display())),
        }
    }

    /// Replaces the entries of the cases that ran and keeps the rest. The
    /// note changes only when one is given.
    pub(crate) fn merge(&mut self, ran: BTreeMap<String, Stats>, note: Option<String>) {
        self.cases.extend(ran);
        if let Some(note) = note {
            self.note = note;
        }
    }

    /// Writes pretty JSON with a trailing newline.
    pub(crate) fn save(&self, path: &Path) -> Result<(), String> {
        let mut text = serde_json::to_string_pretty(self)
            .map_err(|e| format!("baseline {}: {e}", path.display()))?;
        text.push('\n');
        std::fs::write(path, text).map_err(|e| format!("baseline {}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(p95: u64) -> Stats {
        Stats {
            p50_ns: 1,
            p95_ns: p95,
            p99_ns: 3,
            max_ns: 4,
            samples: 5,
            pooled_samples: 25,
            over_8ms: 0,
            over_16ms: 0,
            allocs: 6,
            allocs_max: 6,
            allocs_total: 0,
            alloc_bytes: 7,
            instructions: 8,
            notes: BTreeMap::from([("rate".to_string(), 2.5)]),
        }
    }

    #[test]
    fn merge_replaces_only_what_ran() {
        let mut b = Baseline {
            note: "old".into(),
            cases: BTreeMap::from([("a".into(), stats(1)), ("b".into(), stats(2))]),
        };
        b.merge(
            BTreeMap::from([("b".into(), stats(9)), ("c".into(), stats(3))]),
            None,
        );
        assert_eq!(b.note, "old");
        assert_eq!(b.cases["a"].p95_ns, 1);
        assert_eq!(b.cases["b"].p95_ns, 9);
        assert_eq!(b.cases["c"].p95_ns, 3);
        b.merge(BTreeMap::new(), Some("new".into()));
        assert_eq!(b.note, "new");
    }

    #[test]
    fn file_round_trips_sorted_with_newline() {
        let dir = std::env::temp_dir().join(format!("ev-gauge-baseline-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("b.json");
        let b = Baseline {
            note: "n".into(),
            cases: BTreeMap::from([("z".into(), stats(1)), ("a".into(), stats(2))]),
        };
        b.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with("}\n"));
        assert!(text.find("\"a\"").unwrap() < text.find("\"z\"").unwrap());
        let back = Baseline::load(&path).unwrap();
        assert_eq!(back.cases, b.cases);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn legacy_baseline_round_trips_with_unknown_pooled_count() {
        let text = r#"{"note":"","cases":{"a":{"p50_ns":1,"p95_ns":2,"p99_ns":3,
            "max_ns":4,"samples":5,"over_8ms":0,"over_16ms":0,"allocs":6,
            "alloc_bytes":7,"instructions":8,"notes":{}}}}"#;
        let b: Baseline = serde_json::from_str(text).unwrap();
        assert_eq!(b.cases["a"].samples, 5);
        assert_eq!(b.cases["a"].pooled_samples, 0);
        let saved = serde_json::to_string(&b).unwrap();
        let back: Baseline = serde_json::from_str(&saved).unwrap();
        assert_eq!(back.cases, b.cases);
        assert_eq!(b.cases["a"].allocs, 6);
        assert_eq!((b.cases["a"].allocs_max, b.cases["a"].allocs_total), (0, 0));
    }

    #[test]
    fn missing_file_is_empty_and_bad_file_names_path() {
        let dir =
            std::env::temp_dir().join(format!("ev-gauge-baseline-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("nope.json");
        assert!(Baseline::load(&missing).unwrap().cases.is_empty());
        let bad = dir.join("bad.json");
        std::fs::write(&bad, "{").unwrap();
        let err = Baseline::load(&bad).unwrap_err();
        assert!(err.contains("bad.json"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
