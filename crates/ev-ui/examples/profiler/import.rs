//! Decode at the file boundary. A small gzip file can expand far beyond
//! available memory, so the same bound applies on either side of the decoder.

pub mod browser;
mod firefox;
pub mod instruments;
mod json;
mod speedscope;
pub mod stacks;

use crate::{profile::Profile, trace::Trace};
use flate2::read::MultiGzDecoder;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};

pub enum Recording {
    Frames(Trace),
    Stacks(Profile),
}

impl Recording {
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::load(path).map_err(|err| format!("{}: {err}", path.display()))
    }

    fn load(path: &Path) -> Result<Self, String> {
        let meta = path.metadata().map_err(|e| e.to_string())?;
        if meta.is_dir() {
            return instruments::bundle(path).map(Self::Stacks);
        }
        if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
            return Err("choose a regular profile file up to 256 MiB".into());
        }
        let file = File::open(path).map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(file);
        let prefix = reader.fill_buf().map_err(|e| e.to_string())?;
        if frame_header(prefix) {
            return Trace::read(reader)
                .map(Self::Frames)
                .map_err(|e| e.to_string());
        }
        let bytes = read(reader)?;
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        Self::decode(&name, &bytes)
    }

    pub(super) fn decode(name: &str, bytes: &[u8]) -> Result<Self, String> {
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        if frame_header(bytes) {
            return Trace::read(bytes)
                .map(Self::Frames)
                .map_err(|e| e.to_string());
        }
        external(name.strip_suffix(".gz").unwrap_or(name), bytes).map(Self::Stacks)
    }
}

fn frame_header(prefix: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Format<'a> {
        format: &'a str,
    }
    let line = prefix[..prefix.len().min(2048)]
        .split(|&b| b == b'\n')
        .next()
        .unwrap_or_default();
    line.trim_ascii_start().starts_with(b"{")
        && serde_json::from_slice::<Format<'_>>(line)
            .is_ok_and(|header| header.format.starts_with("ev-ui/self-profiler/"))
}

fn external(name: &str, bytes: &[u8]) -> Result<Profile, String> {
    let bytes = bytes.trim_ascii_start();
    if bytes.starts_with(b"PERFILE2") || bytes.starts_with(b"2ELIFREP") || name == "perf.data" {
        return Err(format!("export perf.data with {}", stacks::PERF_EXPORT));
    }
    if bytes.is_empty() {
        return Err("empty recording".into());
    }
    // both Rust trait names and perf commands can start with '<' or '['.
    let extension = Path::new(name).extension().and_then(|s| s.to_str());
    let text =
        || std::str::from_utf8(bytes).map_err(|_| "expected a UTF-8 recording or gzip export");
    match extension {
        Some("folded" | "collapsed") => return stacks::folded(text()?),
        Some("perf" | "perf-script") => return stacks::perf(text()?),
        _ => {}
    }
    if bytes.starts_with(b"<") {
        return instruments::xml(bytes);
    }
    if matches!(bytes[0], b'{' | b'[') {
        return json::parse(bytes);
    }
    let text = text()?;
    if stacks::looks_like_sample(text) {
        return stacks::sample(text);
    }
    if stacks::looks_like_perf(text) {
        return stacks::perf(text);
    }
    if text
        .lines()
        .find(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#'))
        .is_some_and(|line| line.contains(';'))
    {
        return stacks::folded(text);
    }
    Err(format!(
        "unrecognized profile. For Linux perf, export with {}",
        stacks::PERF_EXPORT
    ))
}

pub const MAX_BYTES: usize = 256 * 1024 * 1024;

pub fn read(mut source: impl BufRead) -> Result<Vec<u8>, String> {
    let gzip = source
        .fill_buf()
        .map_err(|e| e.to_string())?
        .starts_with(&[0x1f, 0x8b]);
    if gzip {
        limited(
            MultiGzDecoder::new(source.take(MAX_BYTES as u64 + 1)),
            MAX_BYTES,
        )
    } else {
        limited(source, MAX_BYTES)
    }
}

fn limited(input: impl Read, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    input
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read profile ({e})"))?;
    if bytes.len() > limit {
        return Err(format!("profile exceeds {limit} bytes"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn perf_commands_can_begin_with_markup_or_brackets() {
        for (name, command) in [("run.perf", "[worker]"), ("run.perf-script.gz", "<app>")] {
            let input = format!("{command} 7/7 [000] 1.100: cpu-clock:u: 10 run (worker)\n");
            let Recording::Stacks(p) = Recording::decode(name, input.as_bytes()).unwrap() else {
                panic!()
            };
            assert_eq!(p.tracks[0].total, 1);
        }
    }

    #[test]
    fn only_the_format_field_identifies_an_ev_frame_log() {
        assert!(!frame_header(br#"{"name":"ev-ui/self-profiler/v1"}"#));
        assert!(frame_header(
            b"{ \"format\": \"ev-ui/self-profiler/v1\" }\n{}"
        ));
    }

    #[test]
    fn dispatch_keeps_measurement_kinds_and_rejects_binary_input() {
        use crate::profile::Kind;
        for bytes in [&b"PERFILE2\0\0"[..], b"2ELIFREP"] {
            let Err(e) = Recording::decode("capture", bytes) else {
                panic!()
            };
            assert!(e.contains("perf script"));
        }
        for bytes in [&b""[..], b"plain text", b"{", b"\xff"] {
            assert!(Recording::decode("capture", bytes).is_err());
        }
        let Recording::Stacks(profile) = Recording::decode("capture", b"foo;bar 5\n").unwrap()
        else {
            panic!()
        };
        assert_eq!(profile.tracks[0].kind, Kind::Aggregate);
        assert_eq!(profile.tracks[0].total, 5);
    }

    #[test]
    fn folded_rust_trait_names_are_not_xml() {
        let text = b"<app::Foo as core::fmt::Debug>::fmt;write 2\n";
        for name in ["profile.folded", "profile.collapsed", "profile.folded.gz"] {
            let Recording::Stacks(p) = Recording::decode(name, text).unwrap() else {
                panic!()
            };
            assert_eq!(p.tracks[0].total, 2);
        }
    }

    #[test]
    fn decodes_by_magic_and_rejects_truncated_or_oversized_input() {
        let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        writer.write_all(b"profile").unwrap();
        let gzip = writer.finish().unwrap();
        for bytes in [&gzip[..], b"profile"] {
            assert_eq!(read(bytes).unwrap(), b"profile");
        }
        assert!(read(&gzip[..gzip.len() - 1]).is_err());
        assert!(limited(MultiGzDecoder::new(&gzip[..]), 6).is_err());
        assert!(limited(&b"profile"[..], 6).is_err());
    }
}
