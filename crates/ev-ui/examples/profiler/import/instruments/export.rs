//! only an explicitly opened Instruments bundle reaches this exporter.
//! never interpret a path or query from the XML itself.

use super::{EXPORT, Profile, xml};
use crate::import::{MAX_BYTES, limited};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const XCODE: &str = "/Applications/Xcode.app/Contents/Developer";
const QUERY: &str = r#"/trace-toc/run/data/table[@schema="time-profile"]"#;
const TIMEOUT: Duration = Duration::from_secs(120);
const EXPIRED: &str = "Instruments export timed out after 120 seconds";

pub fn bundle(path: &Path) -> Result<Profile, String> {
    let path = path
        .canonicalize()
        .map_err(|e| format!("cannot open Instruments bundle ({e})"))?;
    if path
        .extension()
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("trace"))
        || !path.is_dir()
    {
        return Err("expected an Instruments .trace bundle".into());
    }
    let mut command = Command::new("/usr/bin/xcrun");
    if std::env::var_os("DEVELOPER_DIR").is_none()
        && Path::new(XCODE).join("usr/bin/xctrace").is_file()
    {
        command.env("DEVELOPER_DIR", XCODE);
    }
    let mut child = command
        .args(["xctrace", "export", "--input"])
        .arg(path)
        .args(["--xpath", QUERY])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot launch xcrun ({e}), export manually with {EXPORT}"))?;
    let output = collect(&mut child);
    if output.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    xml(&output?)
}

fn collect(child: &mut Child) -> Result<Vec<u8>, String> {
    let stdout = child
        .stdout
        .take()
        .ok_or("missing Instruments export pipe")?;
    let start = Instant::now();
    let (send, receive) = mpsc::sync_channel(1);
    thread::Builder::new()
        .spawn(move || {
            let _ = send.send(limited(stdout, MAX_BYTES));
        })
        .map_err(|e| e.to_string())?;
    let bytes = receive.recv_timeout(TIMEOUT).map_err(|_| EXPIRED)??;
    // an exporter may close stdout before exiting. keep the deadline in
    // force until we have checked and reaped the actual child process.
    while start.elapsed() < TIMEOUT {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if status.success() {
                return Ok(bytes);
            }
            return Err(format!(
                "xctrace export failed ({status}), check Xcode and try {EXPORT}"
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err(EXPIRED.into())
}
