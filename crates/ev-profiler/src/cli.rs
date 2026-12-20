//! choose a recording source before allocating a renderer or opening files.
use std::{ffi::OsString, ops::Range, path::PathBuf};

use crate::{profile::MAX_TRACKS, trace};

pub const VIEWER: bool = cfg!(any(
    target_os = "macos",
    all(target_os = "linux", feature = "linux-preview")
));

pub const HELP: &str = "\
profiler record [--output FILE] [--duration SECONDS] [view options] [--] COMMAND [ARGS...]
profiler [load] FILE [view options]
profiler [load] FILE --benchmark [--timeline] [--frames N] [--null] [--save FILE]
profiler [--live [--save FILE]]
profiler --benchmark [--frames N | --stress] [--null | --screenshot FILE.png] [--save FILE] [--compare BASE]

record runs a program once, saves its profile and opens it. Put all profiler
options before COMMAND. Defaults to a new profile in the current directory.
macOS uses Xcode Time Profiler (.trace), Linux uses perf (.perf).
--duration limits recording on macOS. It does not limit the program's runtime.

View options
  [--track N[,N...]] [--range-ms START..END] [--timeline]
  [--summary | --screenshot FILE.png | --report DIR] [--compare BEFORE]
  [--baseline-track N[,N...]] [--image-alias OLD=NEW]

With no arguments, open the live inspector on macOS or run the CPU benchmark elsewhere.
--live saves up to the last 16384 frames on close. Use new paths for all outputs.
--stress collects 81920 measured callbacks. --frames accepts 1 through 131072.
load, --open or a filename opens a recording on macOS or Linux with linux-preview. --summary prints it without a window.
--timeline opens the time view of a timestamped stack profile.
--track selects a thread or event lane by its 1-based number in the stack report.
List non-overlapping sample tracks in time order to combine their weights.
When comparing a list, specify both --track and --baseline-track.
--range-ms starts at the first timestamp across all tracks. END is exclusive.
Use decimal milliseconds with up to six fractional digits. The end clips to the recording.
Stack reports accept Instruments .trace or Time Profiler XML, macOS sample,
perf script, folded stacks, speedscope, Firefox or Samply processed JSON,
V8 .cpuprofile and Chrome Trace Event JSON, including gzip.
--report creates a local README.md and on macOS includes screenshots. Check for private data.
For stack comparisons use --report and compatible tracks. Use --baseline-track to disambiguate
the baseline. --image-alias pairs renamed binaries without merging other modules.
Frame comparisons require the same backend, size and scale. Screenshots require Metal.
With a stack file, --benchmark replays viewer interactions and measures input and frame callbacks.";

#[derive(Default)]
pub struct Output {
    pub save: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub compare: Option<PathBuf>,
}

#[derive(Default)]
pub struct Inspection {
    pub track: Option<Vec<usize>>,
    pub range: Option<Range<u64>>,
    pub baseline: Option<PathBuf>,
    pub timeline: bool,
    pub mode: Mode,
}

#[derive(Default)]
pub enum Mode {
    #[default]
    Window,
    Summary,
    Screenshot(PathBuf),
    Report(Report),
    Benchmark {
        frames: usize,
        null: bool,
        save: Option<PathBuf>,
    },
}

pub struct Report {
    pub dir: PathBuf,
    pub baseline_track: Option<Vec<usize>>,
    pub alias: Option<(String, String)>,
}

#[derive(Default)]
struct Options {
    view: Inspection,
    output: Output,
    report: Option<PathBuf>,
    baseline_track: Option<Vec<usize>>,
    alias: Option<(String, String)>,
    frames: Option<usize>,
    null: bool,
    summary: bool,
    benchmark: bool,
}

pub enum Task {
    Live(Option<PathBuf>),
    Benchmark {
        frames: usize,
        null: bool,
        output: Output,
    },
    Open {
        input: Input,
        view: Inspection,
    },
    Help,
}

pub enum Input {
    File(PathBuf),
    Record {
        command: Vec<OsString>,
        output: Option<PathBuf>,
        seconds: Option<u32>,
    },
}

enum Source {
    Live,
    Open(Input),
}

// The first positional after record transfers ownership of the rest of
// the command line to the target, without shell expansion.
fn next_option(
    source: &mut Option<Source>,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<Option<String>, String> {
    while let Some(arg) = args.next() {
        if let Some(Source::Open(Input::Record {
            command,
            output,
            seconds,
        })) = source
        {
            if arg == "--output" {
                if output.replace(file(args, "--output")?).is_some() {
                    return Err("choose --output once".into());
                }
                continue;
            }
            if arg == "--duration" {
                let n = args
                    .next()
                    .and_then(|s| s.to_str()?.parse().ok())
                    .filter(|&n| n > 0)
                    .ok_or("--duration needs a positive number of seconds")?;
                if seconds.replace(n).is_some() {
                    return Err("choose --duration once".into());
                }
                continue;
            }
            // Forward everything after the executable, including empty and
            // non-UTF-8 arguments. Never interpret options a second time.
            if arg == "--" || !arg.as_encoded_bytes().starts_with(b"-") {
                if arg != "--" {
                    command.push(arg);
                }
                command.extend(args);
                return Ok(None);
            }
        }
        return arg
            .into_string()
            .map(Some)
            .map_err(|_| "expected a profiler option".into());
    }
    Ok(None)
}

pub fn parse(args: impl Iterator<Item = OsString>) -> Result<Task, String> {
    let mut args = args.peekable();
    let mut options = Options::default();
    let mut source = match args.peek() {
        Some(arg) if arg == "record" => {
            args.next();
            Some(Source::Open(Input::Record {
                command: Vec::new(),
                output: None,
                seconds: None,
            }))
        }
        Some(arg) if arg == "load" => {
            args.next();
            Some(Source::Open(Input::File(file(&mut args, "load")?)))
        }
        Some(arg) if !arg.as_encoded_bytes().starts_with(b"-") => {
            Some(Source::Open(Input::File(file(&mut args, "open")?)))
        }
        _ => None,
    };
    while let Some(option) = next_option(&mut source, &mut args)? {
        let arg = option.as_str();
        match arg {
            "--live" | "--open" => {
                if source.is_some() {
                    return Err("choose --live or --open once".into());
                }
                source = Some(if arg == "--live" {
                    Source::Live
                } else {
                    Source::Open(Input::File(file(&mut args, arg)?))
                });
            }
            "--help" | "-h" => return Ok(Task::Help),
            _ => options.option(arg, &mut args)?,
        }
    }
    options.task(source)
}

fn once<T>(slot: &mut Option<T>, arg: &str, value: T) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err(format!("repeated {arg}"));
    }
    Ok(())
}

fn flag(slot: &mut bool, arg: &str) -> Result<(), String> {
    if std::mem::replace(slot, true) {
        return Err(format!("repeated {arg}"));
    }
    Ok(())
}

impl Options {
    fn option(
        &mut self,
        arg: &str,
        args: &mut impl Iterator<Item = OsString>,
    ) -> Result<(), String> {
        match arg {
            "--range-ms" => {
                let range = args
                    .next()
                    .as_deref()
                    .and_then(std::ffi::OsStr::to_str)
                    .and_then(time_range)
                    .ok_or("--range-ms needs increasing START..END in decimal milliseconds")?;
                once(&mut self.view.range, arg, range)
            }
            "--track" | "--baseline-track" => {
                let value = args
                    .next()
                    .and_then(|s| s.into_string().ok())
                    .unwrap_or_default();
                let mut ids = Vec::new();
                let mut seen = [false; MAX_TRACKS];
                // a list needs room for the combined track too.
                let max = MAX_TRACKS - usize::from(value.contains(','));
                for part in value.split(',') {
                    let id = part
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=max).contains(n))
                        .ok_or_else(|| format!("{arg} needs track numbers in 1..={max}"))?;
                    if std::mem::replace(&mut seen[id - 1], true) {
                        return Err(format!("{arg} repeats track {id}"));
                    }
                    ids.push(id - 1);
                }
                let slot = if arg == "--track" {
                    &mut self.view.track
                } else {
                    &mut self.baseline_track
                };
                once(slot, arg, ids)
            }
            "--image-alias" => {
                let names = args
                    .next()
                    .and_then(|s| s.into_string().ok())
                    .unwrap_or_default();
                let (from, to) = names
                    .split_once('=')
                    .filter(|(a, b)| {
                        !a.trim().is_empty() && !b.trim().is_empty() && !b.contains('=')
                    })
                    .ok_or("--image-alias needs OLD=NEW")?;
                once(&mut self.alias, arg, (from.into(), to.into()))
            }
            "--benchmark" => flag(&mut self.benchmark, arg),
            "--null" => flag(&mut self.null, arg),
            "--timeline" => flag(&mut self.view.timeline, arg),
            "--summary" => flag(&mut self.summary, arg),
            "--save" | "--screenshot" | "--compare" | "--report" => {
                let slot = match arg {
                    "--save" => &mut self.output.save,
                    "--screenshot" => &mut self.output.screenshot,
                    "--compare" => &mut self.output.compare,
                    _ => &mut self.report,
                };
                once(slot, arg, file(args, arg)?)
            }
            "--frames" | "--stress" => {
                let frames = if arg == "--stress" {
                    81_920
                } else {
                    args.next()
                        .and_then(|s| s.to_str()?.parse().ok())
                        .filter(|n| (1..=trace::MAX_FRAMES).contains(n))
                        .ok_or("--frames needs a count between 1 and 131072")?
                };
                once(&mut self.frames, "--frames or --stress", frames)
            }
            _ => Err(format!("unknown argument {arg}")),
        }
    }
}

fn file(args: &mut impl Iterator<Item = OsString>, arg: &str) -> Result<PathBuf, String> {
    args.next()
        .filter(|s| !s.is_empty() && !s.as_encoded_bytes().starts_with(b"--"))
        .map(PathBuf::from)
        .ok_or_else(|| format!("{arg} needs a file path"))
}

// avoid a floating-point round trip at a selection boundary.
fn time_range(s: &str) -> Option<Range<u64>> {
    fn ns(s: &str) -> Option<u64> {
        let (whole, fraction) = match s.split_once('.') {
            Some((whole, fraction)) if (1..=6).contains(&fraction.len()) => (whole, fraction),
            Some(_) => return None,
            None => (s, ""),
        };
        if !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|c| c.is_ascii_digit())
        {
            return None;
        }
        let suffix = fraction
            .bytes()
            .chain(std::iter::repeat(b'0'))
            .take(6)
            .fold(0, |n, digit| n * 10 + u64::from(digit - b'0'));
        whole
            .parse::<u64>()
            .ok()?
            .checked_mul(1_000_000)?
            .checked_add(suffix)
    }
    let (start, end) = s.split_once("..")?;
    let window = ns(start)?..ns(end)?;
    (!window.is_empty()).then_some(window)
}

impl Options {
    fn task(self, source: Option<Source>) -> Result<Task, String> {
        if self.output.screenshot.is_some() && (self.null || !cfg!(target_os = "macos")) {
            return Err("--screenshot requires Metal".into());
        }
        if (self.baseline_track.is_some() || self.alias.is_some())
            && (self.report.is_none() || self.output.compare.is_none())
        {
            return Err("--baseline-track and --image-alias need --compare with --report".into());
        }
        if let Some(Source::Open(input)) = source {
            return self.inspect(input);
        }
        let v = &self.view;
        if v.timeline
            || v.track.is_some()
            || v.range.is_some()
            || self.summary
            || self.report.is_some()
        {
            return Err("view options require a recording".into());
        }
        let measuring = self.benchmark
            || self.null
            || self.frames.is_some()
            || self.output.screenshot.is_some()
            || self.output.compare.is_some();
        if matches!(source, Some(Source::Live)) {
            if measuring {
                return Err("--live accepts only --save".into());
            }
            return Ok(Task::Live(self.output.save));
        }
        if cfg!(target_os = "macos") && !measuring && self.output.save.is_none() {
            return Ok(Task::Live(None));
        }
        Ok(Task::Benchmark {
            frames: self.frames.unwrap_or(1000),
            null: self.null,
            output: self.output,
        })
    }

    fn inspect(self, input: Input) -> Result<Task, String> {
        if let Input::Record { command, .. } = &input {
            if command.first().is_none_or(|arg| arg.is_empty()) {
                return Err("record needs a command. Try profiler record ./my-program".into());
            }
            if self.benchmark {
                return Err("--benchmark needs an existing recording".into());
            }
            if self.output.compare.is_some() && self.report.is_none() {
                return Err("compare stack profiles with --report DIR --compare BEFORE".into());
            }
            if self.view.timeline && !VIEWER && self.report.is_none() {
                return Err("--timeline requires a viewer or report".into());
            }
        }
        if !self.benchmark && (self.frames.is_some() || self.null || self.output.save.is_some()) {
            return Err("use --frames, --null and --save with --benchmark".into());
        }
        let mut view = self.view;
        view.baseline = self.output.compare;
        let tracks = [view.track.as_deref(), self.baseline_track.as_deref()];
        if view.baseline.is_some()
            && tracks.iter().flatten().any(|ids| ids.len() > 1)
            && tracks.contains(&None)
        {
            return Err("comparing track lists requires both --track and --baseline-track".into());
        }
        let outputs = [
            self.summary,
            self.benchmark,
            self.report.is_some(),
            self.output.screenshot.is_some(),
        ];
        if outputs.into_iter().filter(|&v| v).count() > 1 {
            return Err("choose one of --summary, --benchmark, --report or --screenshot".into());
        }
        view.mode = if self.summary {
            if view.timeline {
                return Err("--summary cannot show a stack chart".into());
            }
            Mode::Summary
        } else if self.benchmark {
            if view.baseline.is_some() {
                return Err("explorer benchmarks cannot compare profiles".into());
            }
            Mode::Benchmark {
                frames: self.frames.unwrap_or(1000),
                null: self.null,
                save: self.output.save,
            }
        } else if let Some(dir) = self.report {
            Mode::Report(Report {
                dir,
                baseline_track: self.baseline_track,
                alias: self.alias,
            })
        } else if let Some(path) = self.output.screenshot {
            Mode::Screenshot(path)
        } else {
            Mode::Window
        };
        Ok(Task::Open { input, view })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Task, String> {
        parse(s.split_whitespace().map(OsString::from))
    }

    #[test]
    fn record_requires_a_command_and_preserves_its_arguments() {
        for bad in [
            "record",
            "record --",
            "record --output file.trace",
            "record --duration 0 x",
            "record --duration 2 --duration 1 x",
            "record --output a --output b x",
            "record --benchmark x",
            "record --compare before x",
            "record --compare before --summary x",
            "record --live x",
            "record --open x",
            "record --save file x",
            "record --frames 2 x",
            "--output x",
            "--duration 1",
        ] {
            assert!(args(bad).is_err(), "{bad}");
        }
        assert!(args("record echo --open --help --").is_ok());
        assert!(args("record --report run --compare before x").is_ok());
        assert_eq!(args("record --timeline x").is_ok(), VIEWER);
        assert!(args("record --timeline --report run x").is_ok());
        let tokens = [
            "record",
            "--summary",
            "--duration",
            "2",
            "--",
            "./run",
            "--track",
            "0",
            "a b",
            "",
            "--help",
            "a;b",
        ];
        let task = parse(tokens.map(OsString::from).into_iter());
        assert!(matches!(task, Ok(Task::Open {
            input: Input::Record { command, seconds: Some(2), output: None },
            view: Inspection {track: None, mode: Mode::Summary, ..}
        }) if command == tokens[5..]));
    }

    #[test]
    fn load_or_a_filename_opens_the_same_recording() {
        for command in ["load run.xml", "run.xml", "--open run.xml"] {
            assert!(matches!(
                args(&format!("{command} --track 3 --summary")),
                Ok(Task::Open { input: Input::File(path), view: Inspection {track: Some(ids), mode: Mode::Summary, ..} })
                    if path == std::path::Path::new("run.xml") && ids == [2]
            ));
        }
        for invalid in ["load", "load one two", "one --open two", "--live load two"] {
            assert!(args(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_native_path_survives_without_utf8_conversion() {
        use std::os::unix::ffi::OsStringExt;
        let raw = OsString::from_vec(b"my \xff.trace".to_vec());
        assert!(
            matches!(parse([raw.clone()].into_iter()), Ok(Task::Open { input: Input::File(path), .. }) if path == std::path::Path::new(&raw))
        );
    }

    #[test]
    fn record_and_replay_outputs_are_distinct() {
        for valid in [
            "run.xml --benchmark --timeline --null --save out --frames 15",
            "--open run.xml --benchmark --track 2 --range-ms 0..1",
            "record --report results -- my-command",
            "load after.xml --track 4 --compare before.xml --baseline-track 2 --image-alias old=new --report diff",
            "log.jsonl --report frames",
        ] {
            assert!(args(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "record --benchmark app",
            "file --benchmark --report out",
            "file --report result --timeline --summary",
            "file --report result --screenshot extra.png",
            "file --report report --report report",
            "file --baseline-track 1 --report out",
            "file --compare before --report out --baseline-track 0",
            "file --compare before --report out --image-alias =empty",
            "file --compare before --image-alias old=new",
            "--report out",
            "--live --report out",
            "--benchmark --baseline-track 1",
        ] {
            assert!(args(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn track_lists_are_explicit_and_bounded_before_recording() {
        for valid in [
            "record --summary --track 7,2,10 app",
            "record --summary --track 8192 app",
            "after --track 4,7 --compare before --baseline-track 5,9 --report out",
            "after --track 1 --compare before --baseline-track 2,3 --report out",
        ] {
            assert!(args(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "record --track 0,1 app",
            "record --track 1,01 app",
            "record --track 1, app",
            "record --track ,1 app",
            "record --track 1,,2 app",
            "record --track 2,x app",
            "record --track 1,18446744073709551616 app",
            "record --track 2,8193 app",
            "record --track 8192,1 app",
            "record --track 2,3 --track 1 app",
            "record --compare base --report out --track 2,3 app",
            "record --compare base --report out --baseline-track 2,3 app",
            "record --compare base --report out --track 2 --baseline-track 1,1 app",
        ] {
            assert!(args(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn decimal_windows_preserve_single_nanoseconds() {
        assert_eq!(time_range("12.1..12.100001"), Some(12_100_000..12_100_001));
        assert_eq!(
            time_range("18446744073709.551614..18446744073709.551615"),
            Some(u64::MAX - 1..u64::MAX)
        );
        for bad in [
            "0..0",
            "2..1",
            "..1",
            "0..",
            "1...2",
            "0..1.2.3",
            "0..1.0000001",
            "1e9..2e9",
            "-1..1",
            "0..18446744073709.551616",
        ] {
            assert!(time_range(bad).is_none(), "{bad}");
        }
        assert!(matches!(args("--range-ms 0..1 --open trace --summary"),
            Ok(Task::Open { view:Inspection{range: Some(r),..}, .. }) if r == (0..1_000_000)));
        assert!(args("--range-ms 0..1 --live").is_err());
        assert!(args("--open trace --range-ms 0..1 --range-ms 1..2").is_err());
    }

    #[test]
    fn screenshots_require_metal_before_reading_a_recording() {
        assert_eq!(
            args("--open a --screenshot b.png").is_ok(),
            cfg!(target_os = "macos")
        );
    }

    #[test]
    fn choose_one_source_and_one_destination_for_each_output() {
        assert!(matches!(
            args("--open a --summary"),
            Ok(Task::Open {
                view: Inspection {
                    mode: Mode::Summary,
                    ..
                },
                ..
            })
        ));
        assert!(matches!(args("--save a --live"), Ok(Task::Live(Some(_)))));
        assert!(matches!(
            args("--null --stress"),
            Ok(Task::Benchmark {
                frames: 81_920,
                null: true,
                ..
            })
        ));
        assert!(matches!(
            args("--frames 131072"),
            Ok(Task::Benchmark {
                frames: trace::MAX_FRAMES,
                ..
            })
        ));
        assert!(matches!(
            args("--track 1 --open a"),
            Ok(Task::Open {
                view: Inspection { track: Some(ids), .. },
                ..
            }) if ids == [0]
        ));
        for invalid in [
            "--track 1",
            "--open a --track 0",
            "--open a --track 1 --track 2",
            "--open a --save b",
            "--open a --live",
            "--open a --benchmark --summary",
            "--open a --benchmark --compare old",
            "--open a --benchmark --screenshot b",
            "--open a --benchmark --benchmark",
            "--open a --open b",
            "--open a --frames 1",
            "--open a --null",
            "--open a --summary --screenshot b",
            "--open a --summary --timeline",
            "--timeline",
            "--benchmark --timeline",
            "--benchmark --live",
            "--live --null",
            "--live --compare a",
            "--null --screenshot p",
            "--summary",
            "--save",
            "--open --summary",
            "--compare a --compare b",
            "--frames 0",
            "--frames 131073",
            "--stress --frames 1",
            "--frames foo",
            "--unknown",
        ] {
            assert!(args(invalid).is_err(), "{invalid}");
        }
    }
}
