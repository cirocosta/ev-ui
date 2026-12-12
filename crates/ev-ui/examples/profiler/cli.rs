//! choose a recording source before allocating a renderer or opening files.
use std::path::PathBuf;

use crate::trace;

pub const HELP: &str = "\
profiler [--live [--save FILE]]
profiler --benchmark [--frames N | --stress] [--null | --screenshot FILE.png] [--save FILE] [--compare BASE]
profiler --open FILE [--track N] [--compare BASE] [--summary | --screenshot FILE.png]

With no arguments, open the live inspector on macOS or run the CPU benchmark elsewhere.
--live saves up to the last 16384 frames on close. Use new paths for all outputs.
--stress collects 81920 measured callbacks. --frames accepts 1 through 131072.
--open shows a read-only recording on macOS. --summary prints it without a window.
--track selects a thread or event lane by its 1-based number in the stack report.
Stack reports accept Instruments .trace or Time Profiler XML, macOS sample,
perf script, folded stacks, V8 .cpuprofile and Chrome Trace Event JSON, including gzip.
Screenshots require Metal. Comparisons require the same backend, size and scale.";

#[derive(Default)]
pub struct Output {
    pub save: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub compare: Option<PathBuf>,
}

pub enum Task {
    Live(Option<PathBuf>),
    Benchmark {
        frames: usize,
        null: bool,
        output: Output,
    },
    Open {
        path: PathBuf,
        track: Option<usize>,
        baseline: Option<PathBuf>,
        screenshot: Option<PathBuf>,
        summary: bool,
    },
    Help,
}

#[derive(PartialEq, Eq)]
enum Source {
    Live,
    Benchmark,
    Open(PathBuf),
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Task, String> {
    let mut output = Output::default();
    let mut frames = None;
    let mut source = None;
    let mut track = None;
    let mut null = false;
    let mut summary = false;
    while let Some(arg) = args.next() {
        let mut file = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                .map(PathBuf::from)
                .ok_or_else(|| format!("{arg} needs a file path"))
        };
        match arg.as_str() {
            "--live" | "--benchmark" | "--open" => {
                if source.is_some() {
                    return Err("choose --live, --benchmark or --open once".into());
                }
                source = Some(match arg.as_str() {
                    "--live" => Source::Live,
                    "--open" => Source::Open(file()?),
                    _ => Source::Benchmark,
                });
            }
            "--track" => {
                if track.is_some() {
                    return Err("choose --track once".into());
                }
                track = Some(
                    args.next()
                        .and_then(|s| s.parse::<usize>().ok())
                        .and_then(|n| n.checked_sub(1))
                        .ok_or("--track needs a positive index")?,
                );
            }
            "--null" => null = true,
            "--summary" => summary = true,
            "--save" | "--screenshot" | "--compare" => {
                let slot = match arg.as_str() {
                    "--save" => &mut output.save,
                    "--screenshot" => &mut output.screenshot,
                    _ => &mut output.compare,
                };
                if slot.replace(file()?).is_some() {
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
                        .and_then(|s| s.parse().ok())
                        .filter(|n| (1..=trace::MAX_FRAMES).contains(n))
                        .ok_or("--frames needs a count between 1 and 131072")?
                });
            }
            "--help" | "-h" => return Ok(Task::Help),
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    task(source, output, frames, track, null, summary)
}

fn task(
    source: Option<Source>,
    output: Output,
    frames: Option<usize>,
    track: Option<usize>,
    null: bool,
    summary: bool,
) -> Result<Task, String> {
    if summary && (!matches!(source, Some(Source::Open(_))) || output.screenshot.is_some()) {
        return Err("--summary requires --open without --screenshot".into());
    }
    if let Some(Source::Open(path)) = source {
        if frames.is_some() || null || output.save.is_some() {
            return Err("--open cannot record new samples".into());
        }
        return Ok(Task::Open {
            path,
            track,
            baseline: output.compare,
            screenshot: output.screenshot,
            summary,
        });
    }
    if track.is_some() {
        return Err("--track requires --open".into());
    }
    let measuring =
        null || frames.is_some() || output.screenshot.is_some() || output.compare.is_some();
    if source == Some(Source::Live) {
        if measuring {
            return Err("--live accepts only --save".into());
        }
        return Ok(Task::Live(output.save));
    }
    if cfg!(target_os = "macos") && source.is_none() && !measuring && output.save.is_none() {
        return Ok(Task::Live(None));
    }
    if null && output.screenshot.is_some() {
        return Err("--screenshot requires Metal".into());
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
        parse(s.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn choose_one_source_and_one_destination_for_each_output() {
        assert!(matches!(
            args("--open a --summary"),
            Ok(Task::Open { summary: true, .. })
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
