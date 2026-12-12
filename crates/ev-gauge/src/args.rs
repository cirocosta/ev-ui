//! Command-line arguments of `perf`.

use std::path::PathBuf;

/// Timed rounds when `--rounds` is not given.
const DEFAULT_ROUNDS: usize = 5;

/// What `perf` was asked to do.
#[derive(Debug, PartialEq)]
pub(crate) struct Options {
    pub prefixes: Vec<String>,
    pub list: bool,
    pub rounds: usize,
    pub write_baseline: bool,
    pub force: bool,
    pub json: Option<PathBuf>,
    pub note: Option<String>,
}

/// The usage text, printed on a bad argument.
pub(crate) const USAGE: &str = "\
usage: perf [CASE_PREFIX...] [--list] [--rounds=N] [--write-baseline]
            [--note=TEXT] [--force] [--json=PATH]

  CASE_PREFIX       run the cases whose names start with it (default: all)
  --list            print case names and exit
  --rounds=N        timed rounds after one warm-up round (default 5)
  --write-baseline  record this run in the baseline (merges by case)
  --note=TEXT       replace the baseline's note
  --force           allow --write-baseline under high load
  --json=PATH       also write this run's stats as baseline-shaped JSON";

/// Parses the arguments after `perf`.
pub(crate) fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        prefixes: Vec::new(),
        list: false,
        rounds: DEFAULT_ROUNDS,
        write_baseline: false,
        force: false,
        json: None,
        note: None,
    };
    for arg in args {
        match arg.split_once('=') {
            None if arg == "--list" => o.list = true,
            None if arg == "--write-baseline" => o.write_baseline = true,
            None if arg == "--force" => o.force = true,
            Some(("--rounds", n)) => {
                o.rounds = n
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("--rounds needs a positive number, got {n:?}"))?;
            }
            Some(("--json", path)) if !path.is_empty() => o.json = Some(PathBuf::from(path)),
            Some(("--note", text)) => o.note = Some(text.to_string()),
            _ if arg.starts_with('-') => return Err(format!("unknown argument {arg:?}")),
            _ => o.prefixes.push(arg.clone()),
        }
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(args: &[&str]) -> Result<Options, String> {
        parse(&args.iter().map(|a| (*a).to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn defaults() {
        let o = parse_all(&[]).unwrap();
        assert_eq!(o.rounds, 5);
        assert!(o.prefixes.is_empty() && !o.list && !o.write_baseline && !o.force);
        assert!(o.json.is_none() && o.note.is_none());
    }

    #[test]
    fn reads_every_flag() {
        let o = parse_all(&[
            "desk.",
            "ui",
            "--list",
            "--rounds=3",
            "--write-baseline",
            "--force",
            "--json=/tmp/x.json",
            "--note=a b=c",
        ])
        .unwrap();
        assert_eq!(o.prefixes, ["desk.", "ui"]);
        assert!(o.list && o.write_baseline && o.force);
        assert_eq!(o.rounds, 3);
        assert_eq!(o.json, Some(PathBuf::from("/tmp/x.json")));
        assert_eq!(o.note.as_deref(), Some("a b=c"));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse_all(&["--nope"]).is_err());
        assert!(parse_all(&["--rounds=0"]).is_err());
        assert!(parse_all(&["--rounds=x"]).is_err());
        assert!(parse_all(&["--rounds"]).is_err());
        assert!(parse_all(&["--json="]).is_err());
        assert!(parse_all(&["--list=1"]).is_err());
    }
}
