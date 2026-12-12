//! Route an imported recording once. Reports use the same selection, chart
//! and replay statistics as the interactive inspector.
use crate::{
    Explorer, bench, capture,
    cli::{Input, Inspection, Mode, Output, Report},
    evidence,
    import::Recording,
    inspect,
    profile::Profile,
    trace::Trace,
};
use std::{fs, io::Write, ops::Range, path::Path};

pub fn run(input: Input, view: Inspection) -> Result<(), String> {
    let destination = match &view.mode {
        Mode::Report(report) => Some(capture::fresh_path(&report.dir)?),
        Mode::Screenshot(path) => Some(capture::fresh_path(path)?),
        _ => None,
    };
    // read the baseline before a workload can create or replace it.
    let prior = view.baseline.as_deref().map(Recording::open).transpose()?;
    let (recording, path) = match input {
        Input::File(path) => (Recording::open(&path)?, path),
        Input::Record {
            command,
            output,
            seconds,
        } => {
            if matches!(prior, Some(Recording::Frames(_))) {
                return Err("cannot compare a stack profile with a frame log".into());
            }
            if let (Some(output), Some(dest)) = (&output, destination)
                && capture::fresh_path(output)? == dest
            {
                return Err("choose separate recording and report or screenshot paths".into());
            }
            capture::record(&command, output.as_deref(), seconds)?
        }
    };
    match (recording, prior) {
        (Recording::Frames(trace), None) => frames(trace, view, None),
        (Recording::Frames(trace), Some(Recording::Frames(base))) => {
            frames(trace, view, Some(&base))
        }
        (Recording::Stacks(profile), None) => stacks(&path, profile, view, None),
        (Recording::Stacks(profile), Some(Recording::Stacks(base))) => {
            stacks(&path, profile, view, Some(base))
        }
        _ => Err("cannot compare a stack profile with a frame log".into()),
    }
}

fn frames(trace: Trace, view: Inspection, prior: Option<&Trace>) -> Result<(), String> {
    if view.timeline
        || view.track.is_some()
        || view.range.is_some()
        || matches!(view.mode, Mode::Benchmark { .. })
    {
        return Err(
            "--timeline, --track, --range-ms and viewer benchmarks need a stack profile".into(),
        );
    }
    let baseline = bench::report(trace.backend, &trace.history, prior)?;
    match view.mode {
        Mode::Summary => Ok(()),
        Mode::Report(report) => {
            if report.alias.is_some() || report.baseline_track.is_some() {
                return Err("--baseline-track and --image-alias need stack profiles".into());
            }
            let image = cfg!(target_os = "macos").then_some("profile.png");
            let markdown = evidence::frames(&trace, prior, image);
            report.write(&markdown, || {
                #[cfg(target_os = "macos")]
                bench::screenshot(trace.history, baseline, report.dir.join("profile.png"))?;
                Ok(())
            })
        }
        Mode::Screenshot(path) => inspect(trace.history, baseline, Some(&path)),
        Mode::Window => inspect(trace.history, baseline, None),
        Mode::Benchmark { .. } => unreachable!(),
    }
}

fn viewer(
    path: &Path,
    profile: Profile,
    track: usize,
    range: Range<u64>,
    time: bool,
) -> Result<Box<Explorer>, String> {
    let file = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut view = Box::new(Explorer::new(profile, file, track, range));
    if time {
        view.show_time()?;
    }
    Ok(view)
}

fn stacks(
    path: &Path,
    profile: Profile,
    view: Inspection,
    prior: Option<Profile>,
) -> Result<(), String> {
    if view.baseline.is_some() && !matches!(view.mode, Mode::Report(_)) {
        return Err("compare stack profiles with --report DIR --compare BEFORE".into());
    }
    let time = view.timeline;
    let track = view
        .track
        .unwrap_or_else(|| profile.primary(time || view.range.is_some()));
    let active = profile
        .tracks
        .get(track)
        .ok_or_else(|| format!("--track must be in 1..={}", profile.tracks.len()))?;
    let range = profile.window(active, view.range.clone())?;
    if matches!(view.mode, Mode::Summary)
        || (!cfg!(target_os = "macos") && matches!(view.mode, Mode::Window))
    {
        if time {
            return Err("--timeline requires a viewer or benchmark".into());
        }
        print!("{}", profile.summary(track, &range));
        return Ok(());
    }
    let after = viewer(path, profile, track, range, time)?;
    match view.mode {
        Mode::Benchmark { frames, null, save } => {
            let output = Output {
                save,
                ..Output::default()
            };
            bench::run(
                frames,
                null || !cfg!(target_os = "macos"),
                &output,
                Some(after),
            )
        }
        Mode::Report(report) => {
            let selection = after.evidence("profile.png");
            let before = if let Some((path, profile)) = view.baseline.as_deref().zip(prior) {
                let (id, range) = evidence::baseline(
                    &selection.profile.tracks[track],
                    selection.range,
                    &profile,
                    report.baseline_track,
                    view.range,
                )?;
                Some(viewer(path, profile, id, range, time)?)
            } else {
                None
            };
            let markdown = evidence::stacks(
                selection,
                before.as_ref().map(|v| v.evidence("before.png")),
                report.alias.as_ref().map(|(a, b)| (a.as_str(), b.as_str())),
            )?;
            report.write(&markdown, || {
                #[cfg(target_os = "macos")]
                {
                    bench::stack_screenshot(after, report.dir.join("profile.png"))?;
                    if let Some(prior) = before {
                        bench::stack_screenshot(prior, report.dir.join("before.png"))?;
                    }
                }
                Ok(())
            })
        }
        #[cfg(target_os = "macos")]
        Mode::Screenshot(out) => bench::stack_screenshot(after, out),
        #[cfg(target_os = "macos")]
        Mode::Window => crate::native::run(crate::native::Launch::Explore(after)),
        _ => unreachable!("viewer availability checked during argument parsing"),
    }
}

impl Report {
    fn write(
        &self,
        markdown: &str,
        screenshots: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(&self.dir)
            .map_err(|e| format!("{}: {e}", self.dir.display()))?;
        screenshots()?;
        let file = self.dir.join("README.md");
        fs::File::create_new(&file)
            .and_then(|mut out| out.write_all(markdown.as_bytes()))
            .map_err(|e| format!("{}: {e}", file.display()))?;
        eprintln!(
            "Wrote {}. Check symbols and screenshots for private information before sharing.",
            file.display()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(name: &str) -> Report {
        Report {
            dir: std::env::temp_dir().join(format!("ev-ui-{name}-{}", std::process::id())),
            baseline_track: None,
            alias: None,
        }
    }

    #[test]
    fn reports_never_overwrite_or_advertise_missing_images() {
        let r = report("create");
        let path = r.dir.join("README.md");
        r.write("test", || {
            assert!(!path.exists());
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "test");
        assert!(
            r.write("different", || panic!("existing directory"))
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "test");
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&r.dir.metadata().unwrap().permissions())
                & 0o777,
            0o700
        );
        let dir = r.dir.clone();
        let input = Input::Record {
            command: vec!["not-a-command".into()],
            output: None,
            seconds: None,
        };
        let view = Inspection {
            mode: Mode::Report(r),
            ..Inspection::default()
        };
        assert!(run(input, view).unwrap_err().contains("already exists"));
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
        let r = report("partial");
        assert_eq!(
            r.write("profile", || Err("no screenshot".into()))
                .unwrap_err(),
            "no screenshot"
        );
        assert!(!r.dir.join("README.md").exists());
        fs::remove_dir(r.dir).unwrap();
    }

    #[test]
    fn capture_requires_an_existing_baseline_and_fresh_destinations() {
        let r = report("same-file");
        let input = || Input::Record {
            command: vec!["not-a-command".into()],
            output: Some(r.dir.with_extension("invalid")),
            seconds: None,
        };
        // the invalid recording extension prevents launching any recorder even
        // if preflight regresses.
        let view = Inspection {
            mode: Mode::Report(report("separate")),
            baseline: Some(r.dir.with_extension("invalid")),
            ..Inspection::default()
        };
        assert!(run(input(), view).unwrap_err().contains("same-file"));
        let view = Inspection {
            mode: Mode::Screenshot(std::env::current_dir().unwrap()),
            ..Inspection::default()
        };
        assert!(run(input(), view).unwrap_err().contains("already exists"));
    }

    #[test]
    fn incompatible_comparisons_leave_no_directory() {
        let report = report("rejected");
        let path = report.dir.with_extension("folded");
        let dir = report.dir.clone();
        fs::File::create_new(&path)
            .unwrap()
            .write_all(b"before;paint 8\n")
            .unwrap();
        let view = Inspection {
            mode: Mode::Report(Report {
                baseline_track: Some(1),
                ..report
            }),
            baseline: Some(path.clone()),
            ..Inspection::default()
        };
        assert!(
            run(Input::File(path.clone()), view)
                .unwrap_err()
                .contains("--baseline-track")
        );
        assert!(!dir.exists());
        fs::remove_file(path).unwrap();
    }
}
