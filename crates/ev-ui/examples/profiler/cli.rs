//! choose a recording source before allocating a renderer or opening files.
use std::{ffi::OsString, ops::Range, path::PathBuf};

use crate::trace;

pub const HELP: &str = "\
profiler record [--output FILE] [--duration SECONDS] [view options] [--] COMMAND [ARGS...]
profiler [load] FILE [view options]
profiler [--live [--save FILE]]
profiler --benchmark [--frames N | --stress] [--null | --screenshot FILE.png] [--save FILE] [--compare BASE]

record runs a program once, saves its profile and opens it. Put all profiler
options before COMMAND. Defaults to a new profile in the current directory.
macOS uses Xcode Time Profiler (.trace), Linux uses perf (.perf) and prints a summary.
--duration limits recording on macOS. It does not limit the program's runtime.

View options
  [--track N] [--range-ms START..END] [--compare BASE] [--summary | [--timeline] [--screenshot FILE.png]]

With no arguments, open the live inspector on macOS or run the CPU benchmark elsewhere.
--live saves up to the last 16384 frames on close. Use new paths for all outputs.
--stress collects 81920 measured callbacks. --frames accepts 1 through 131072.
load, --open or a filename opens a recording on macOS. --summary prints it without a window.
--timeline opens the time view of a timestamped stack profile.
--track selects a thread or event lane by its 1-based number in the stack report.
--range-ms starts at the first timestamp across all tracks. END is exclusive.
Use decimal milliseconds with up to six fractional digits. The end clips to the recording.
Stack reports accept Instruments .trace or Time Profiler XML, macOS sample,
perf script, folded stacks, speedscope, Firefox or Samply processed JSON,
V8 .cpuprofile and Chrome Trace Event JSON, including gzip.
Screenshots require Metal. Comparisons require the same backend, size and scale.";

#[derive(Default)]
pub struct Output {
    pub save: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub compare: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Default,
    Timeline,
    Summary,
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
        track: Option<usize>,
        range: Option<Range<u64>>,
        baseline: Option<PathBuf>,
        screenshot: Option<PathBuf>,
        display: Display,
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
    Benchmark,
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
    let mut output = Output::default();
    let mut frames = None;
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
    let mut track = None;
    let mut range = None;
    let mut null = false;
    let mut display = Display::Default;
    while let Some(option) = next_option(&mut source, &mut args)? {
        let arg = option.as_str();
        match arg {
            "--live" | "--benchmark" | "--open" => {
                if source.is_some() {
                    return Err("choose --live, --benchmark or --open once".into());
                }
                source = Some(match arg {
                    "--live" => Source::Live,
                    "--open" => Source::Open(Input::File(file(&mut args, arg)?)),
                    _ => Source::Benchmark,
                });
            }
            "--range-ms" => {
                if range.is_some() {
                    return Err("choose --range-ms once".into());
                }
                range = Some(
                    args.next()
                        .as_deref()
                        .and_then(std::ffi::OsStr::to_str)
                        .and_then(time_range)
                        .ok_or("--range-ms needs increasing START..END in decimal milliseconds")?,
                );
            }
            "--track" => {
                if track.is_some() {
                    return Err("choose --track once".into());
                }
                track = Some(
                    args.next()
                        .and_then(|s| s.to_str()?.parse::<usize>().ok())
                        .and_then(|n| n.checked_sub(1))
                        .ok_or("--track needs a positive index")?,
                );
            }
            "--null" => null = true,
            "--timeline" | "--summary" => {
                if display != Display::Default {
                    return Err("choose --timeline or --summary once".into());
                }
                display = if arg == "--timeline" {
                    Display::Timeline
                } else {
                    Display::Summary
                };
            }
            "--save" | "--screenshot" | "--compare" => {
                let slot = match arg {
                    "--save" => &mut output.save,
                    "--screenshot" => &mut output.screenshot,
                    _ => &mut output.compare,
                };
                if slot.replace(file(&mut args, arg)?).is_some() {
                    return Err(format!("repeated {arg}"));
                }
            }
            "--frames" | "--stress" => {
                if frames.is_some() {
                    return Err("choose --frames or --stress once".into());
                }
                frames = Some(if arg == "--stress" {
                    81_920
                } else {
                    args.next()
                        .and_then(|s| s.to_str()?.parse().ok())
                        .filter(|n| (1..=trace::MAX_FRAMES).contains(n))
                        .ok_or("--frames needs a count between 1 and 131072")?
                });
            }
            "--help" | "-h" => return Ok(Task::Help),
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    task(source, output, frames, track, range, null, display)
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

fn task(
    source: Option<Source>,
    output: Output,
    frames: Option<usize>,
    track: Option<usize>,
    range: Option<Range<u64>>,
    null: bool,
    display: Display,
) -> Result<Task, String> {
    if display == Display::Timeline && !matches!(source, Some(Source::Open(_))) {
        return Err("--timeline requires --open".into());
    }
    if display == Display::Summary
        && (!matches!(source, Some(Source::Open(_))) || output.screenshot.is_some())
    {
        return Err("--summary requires --open without --screenshot".into());
    }
    if output.screenshot.is_some() && (null || !cfg!(target_os = "macos")) {
        return Err("--screenshot requires Metal".into());
    }
    if let Some(Source::Open(input)) = source {
        if let Input::Record { command, .. } = &input
            && command.first().is_none_or(|arg| arg.is_empty())
        {
            return Err("record needs a command. Try profiler record ./my-program".into());
        }
        if frames.is_some() || null || output.save.is_some() {
            return Err("use --frames, --null and --save with the self-profiler".into());
        }
        return Ok(Task::Open {
            input,
            track,
            range,
            baseline: output.compare,
            screenshot: output.screenshot,
            display,
        });
    }
    if track.is_some() || range.is_some() {
        return Err("--track and --range-ms require --open".into());
    }
    let measuring =
        null || frames.is_some() || output.screenshot.is_some() || output.compare.is_some();
    if matches!(source, Some(Source::Live)) {
        if measuring {
            return Err("--live accepts only --save".into());
        }
        return Ok(Task::Live(output.save));
    }
    if cfg!(target_os = "macos") && source.is_none() && !measuring && output.save.is_none() {
        return Ok(Task::Live(None));
    }
    Ok(Task::Benchmark {
        frames: frames.unwrap_or(1000),
        null,
        output,
    })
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
            track: None, display: Display::Summary, ..
        }) if command == tokens[5..]));
    }

    #[test]
    fn load_or_a_filename_opens_the_same_recording() {
        for command in ["load run.xml", "run.xml", "--open run.xml"] {
            assert!(matches!(
                args(&format!("{command} --track 3 --summary")),
                Ok(Task::Open { input: Input::File(path), track: Some(2), display: Display::Summary, .. })
                    if path == std::path::Path::new("run.xml")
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
            Ok(Task::Open { range: Some(r), .. }) if r == (0..1_000_000)));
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
                display: Display::Summary,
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
            Ok(Task::Open { track: Some(0), .. })
        ));
        for invalid in [
            "--track 1",
            "--open a --track 0",
            "--open a --track 1 --track 2",
            "--open a --save b",
            "--open a --live",
            "--open a --benchmark",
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
