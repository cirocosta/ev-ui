//! run a workload once and return the imported recording and its saved path.

use crate::{
    import::Recording,
    profile::{Kind, Profile, Track, Unit},
};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::{
    ffi::OsString,
    fs,
    io::{BufReader, ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
mod tests;

const PERF_EVENT: &str = "cpu-clock:u";

pub fn compatible_baseline(track: &Track) -> bool {
    if cfg!(target_os = "macos") {
        track.kind == Kind::Points && track.unit == Unit::Time && track.perf_event.is_none()
    } else {
        cfg!(target_os = "linux") && perf_baseline(track)
    }
}

fn perf_baseline(track: &Track) -> bool {
    // leave the exact modifier check to the exported event when the
    // baseline names the clock without any modifiers.
    track.kind == Kind::Points
        && track.unit == Unit::Samples
        && matches!(track.perf_event.as_deref(), Some(PERF_EVENT | "cpu-clock"))
}

pub fn record(
    command: &[OsString],
    output: Option<&Path>,
    seconds: Option<u32>,
) -> Result<(Recording, PathBuf), String> {
    if command.first().is_none_or(|program| program.is_empty()) {
        return Err("record needs a command".into());
    }
    let extension = if cfg!(target_os = "macos") {
        "trace"
    } else if cfg!(target_os = "linux") {
        if seconds.is_some() {
            return Err("--duration requires macOS. perf records until the command exits".into());
        }
        "perf"
    } else {
        return Err("record requires macOS with Xcode or Linux with perf".into());
    };
    if seconds == Some(0) {
        return Err("--duration needs a positive number of seconds".into());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    let id = format!("{}-{}", now.as_nanos(), std::process::id());
    let path = destination(output, extension, &id)?;
    // keep configuration and raw perf samples private beside the destination.
    let scratch = path.with_file_name(format!(".profiler-{id}"));
    let mut directory = fs::DirBuilder::new();
    #[cfg(unix)]
    directory.mode(0o700);
    directory
        .create(&scratch)
        .map_err(|e| format!("{}: {e}", scratch.display()))?;
    eprintln!("recording to {}", path.display());
    let result = if cfg!(target_os = "macos") {
        instruments(command, &path, &scratch, seconds).and_then(|()| Recording::open(&path))
    } else {
        let raw = scratch.join("perf.data");
        perf(
            &mut perf_record(command, &raw),
            &mut perf_script(&raw),
            &raw,
            &path,
        )
        .map(Recording::Stacks)
    };
    let _ = fs::remove_dir(scratch);
    Ok((result?, path))
}

fn destination(output: Option<&Path>, extension: &str, id: &str) -> Result<PathBuf, String> {
    let path = output.map_or_else(
        || PathBuf::from(format!("profile-{id}.{extension}")),
        Path::to_owned,
    );
    if path.extension().is_none_or(|ext| ext != extension) {
        return Err(format!("--output needs a new .{extension} path"));
    }
    fresh_path(&path)
}

pub fn fresh_path(path: &Path) -> Result<PathBuf, String> {
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    // an existing directory makes xctrace choose a nested filename. reject
    // dangling links too, so the recorder cannot follow one to a new file.
    match path.symlink_metadata() {
        Ok(_) => Err(format!("{} already exists", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let parent = path.parent().ok_or("missing output directory")?;
            let dir = parent
                .canonicalize()
                .map_err(|e| format!("{}: {e}", parent.display()))?;
            if !dir.is_dir() {
                return Err(format!("{} is not a directory", dir.display()));
            }
            Ok(dir.join(path.file_name().ok_or("missing output name")?))
        }
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub(crate) fn xctrace() -> Command {
    const XCODE: &str = "/Applications/Xcode.app/Contents/Developer";
    let mut command = Command::new("/usr/bin/xcrun");
    if std::env::var_os("DEVELOPER_DIR").is_none()
        && Path::new(XCODE).join("usr/bin/xctrace").is_file()
    {
        command.env("DEVELOPER_DIR", XCODE);
    }
    command.arg("xctrace");
    command
}

fn time_profiler(
    command: &[OsString],
    path: &Path,
    options: &Path,
    seconds: Option<u32>,
) -> Command {
    let mut tool = xctrace();
    tool.args([
        "record",
        "--no-prompt",
        "--template",
        "Time Profiler",
        "--output",
    ])
    .arg(path)
    .arg("--recording-options")
    .arg(options)
    .args(["--target-stdin", "-", "--target-stdout", "-"]);
    if let Some(seconds) = seconds {
        tool.args(["--time-limit", &format!("{seconds}s")]);
    }
    tool.args(["--launch", "--"]).args(command);
    tool
}

fn instruments(
    command: &[OsString],
    path: &Path,
    scratch: &Path,
    seconds: Option<u32>,
) -> Result<(), String> {
    let options = scratch.join("options.json");
    // the stock template also collects OS logs, which we never import.
    fs::write(&options, r#"{"Points of Interest":{"excludeOSLogs":true}}"#)
        .map_err(|e| format!("{}: {e}", options.display()))?;
    let status = time_profiler(command, path, &options, seconds).status();
    let _ = fs::remove_file(options);
    let status = status.map_err(|e| format!("cannot launch xcrun xctrace ({e})"))?;
    instruments_status(status, path)
}

fn instruments_status(status: std::process::ExitStatus, path: &Path) -> Result<(), String> {
    if !status.success() {
        return Err(if path.is_dir() {
            format!(
                "xctrace record failed ({status}). Try profiler load '{}' --summary",
                path.to_string_lossy().replace('\'', "'\\''")
            )
        } else {
            format!(
                "xctrace record failed ({status}). Check the command, Xcode and profiling permissions"
            )
        });
    }
    if !path.is_dir() {
        return Err(format!("xctrace did not save {}", path.display()));
    }
    Ok(())
}

fn perf_record(command: &[OsString], raw: &Path) -> Command {
    let mut tool = Command::new("perf");
    tool.args([
        "record",
        "-e",
        PERF_EVENT,
        "-F",
        "99",
        "--call-graph",
        "dwarf",
        "-o",
    ])
    .arg(raw)
    .arg("--")
    .args(command);
    tool
}

fn perf_script(raw: &Path) -> Command {
    let mut tool = Command::new("perf");
    tool.args(["script", "--ns", "-i"])
        .arg(raw)
        .args(["-F", "comm,pid,tid,cpu,time,event,ip,sym,dso"]);
    tool
}

fn export_perf(tool: &mut Command, raw: &Path, path: &Path) -> Result<Profile, String> {
    let mut child = tool
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot launch perf script ({e})"))?;
    let bytes = crate::import::read(BufReader::new(child.stdout.take().expect("piped stdout")));
    if bytes.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let bytes = bytes?;
    if !status.success() {
        return Err(format!("perf script failed ({status})"));
    }
    if bytes.is_empty() {
        return Err("no perf samples. Try a longer workload".into());
    }
    let Recording::Stacks(profile) = Recording::decode("recording.perf", &bytes)? else {
        return Err("perf script produced a frame log".into());
    };
    // finish writing in the private directory. a hard link publishes the
    // complete file without replacing an output created during recording.
    let staged = raw.with_extension("perf");
    let mut output = fs::OpenOptions::new();
    #[cfg(unix)]
    output.mode(0o600);
    let mut file = output
        .write(true)
        .create_new(true)
        .open(&staged)
        .map_err(|e| format!("{}: {e}", staged.display()))?;
    let result = file
        .write_all(&bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::hard_link(&staged, path));
    let _ = fs::remove_file(staged);
    result.map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(profile)
}

fn perf(
    record: &mut Command,
    script: &mut Command,
    raw: &Path,
    path: &Path,
) -> Result<Profile, String> {
    let status = record
        .status()
        .map_err(|e| format!("cannot launch perf record ({e}). Install Linux perf"))?;
    if !raw.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
        let _ = fs::remove_file(raw);
        return Err(format!(
            "perf record produced no data ({status}). Check the command and profiling permissions"
        ));
    }
    // a workload can fail after producing useful samples. preserve the raw
    // recording until an importable profile is safely published.
    let profile = export_perf(script, raw, path).map_err(|e| {
        format!(
            "{e}. perf record returned {status}. Raw recording at {}",
            raw.display()
        )
    })?;
    let _ = fs::remove_file(raw);
    if !status.success() {
        return Err(format!(
            "perf record failed ({status}). Try profiler load {}",
            path.display()
        ));
    }
    Ok(profile)
}
