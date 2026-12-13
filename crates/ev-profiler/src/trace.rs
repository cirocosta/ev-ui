//! Versioned JSON Lines. The first record describes the scope tree.
//! One sample per line keeps loading bounded and makes partial files detectable.
//! No file access occurs while a frame is being measured.

use std::fs::File;
use std::io::{self, BufRead, BufWriter, Read, Write};
use std::path::Path;

use crate::VISIBLE;
use crate::record::{History, Sample, Scope};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub const MAX_FRAMES: usize = 131_072;
const VERSION: &str = "ev-ui/self-profiler/v1";
const RECORD_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Backend {
    Null,
    Metal,
    AppKit,
    ExplorerNull,
    ExplorerMetal,
}

impl Backend {
    pub fn explorer(self) -> bool {
        matches!(self, Self::ExplorerNull | Self::ExplorerMetal)
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Header {
    format: String,
    backend: Backend,
    frames: usize,
    warmup: usize,
    // ns arrays use this order. each entry names its direct children.
    scopes: Vec<(Scope, Vec<Scope>)>,
}

impl Header {
    fn new(backend: Backend, frames: usize) -> Self {
        Self {
            format: VERSION.into(),
            backend,
            frames,
            warmup: if backend == Backend::AppKit {
                0
            } else {
                VISIBLE
            },
            scopes: Scope::ALL
                .iter()
                .map(|&s| (s, s.children().to_vec()))
                .collect(),
        }
    }
}

pub struct Trace {
    pub backend: Backend,
    pub history: History,
}

impl Trace {
    pub fn open(path: &Path) -> Result<Self, String> {
        match crate::import::Recording::open(path)? {
            crate::import::Recording::Frames(trace) => Ok(trace),
            crate::import::Recording::Stacks(_) => {
                Err("cannot compare a frame log with a stack profile".into())
            }
        }
    }

    pub fn baseline(&self, backend: Backend, recording: &History) -> Result<(), String> {
        if self.backend.explorer() || backend.explorer() {
            return Err("cannot compare explorer logs without a profile identity".into());
        }
        let size = self.history.samples[0].viewport.map(f32::to_bits);
        if self.backend != backend
            || self
                .history
                .samples
                .iter()
                .chain(&recording.samples)
                .any(|sample| sample.viewport.map(f32::to_bits) != size)
        {
            return Err("comparison needs the same backend, fixed size and display scale".into());
        }
        Ok(())
    }

    pub(crate) fn read(mut input: impl BufRead) -> io::Result<Self> {
        let mut bytes = Vec::with_capacity(RECORD_BYTES);
        let header: Header = read_one(&mut input, &mut bytes)?;
        if !(1..=MAX_FRAMES).contains(&header.frames)
            || header != Header::new(header.backend, header.frames)
        {
            return Err(invalid("invalid frame count, format or scope tree"));
        }
        let mut history = History::new(header.frames);
        for _ in 0..header.frames {
            let sample = read_one(&mut input, &mut bytes)?;
            validate(&sample, history.samples.back(), header.backend)?;
            history.push(sample);
        }
        if !input.fill_buf()?.is_empty() {
            return Err(invalid("unexpected records after last sample"));
        }
        Ok(Self {
            backend: header.backend,
            history,
        })
    }
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn read_one<T: DeserializeOwned>(input: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<T> {
    bytes.clear();
    input.take(RECORD_BYTES as u64).read_until(b'\n', bytes)?;
    if !bytes.ends_with(b"\n") {
        return Err(invalid("truncated or oversized record"));
    }
    serde_json::from_slice(bytes).map_err(Into::into)
}

fn validate(sample: &Sample, prev: Option<&Sample>, backend: Backend) -> io::Result<()> {
    if backend.explorer() != sample.interaction.is_some()
        || (!backend.explorer() && sample.input_heap.is_some())
        || (backend == Backend::ExplorerMetal && sample.gpu_ns.unwrap_or(0) == 0)
        || (backend == Backend::ExplorerNull && sample.gpu_ns.is_some())
        || (backend.explorer() && sample.ns[Scope::Analyze as usize..].iter().any(|&n| n != 0))
    {
        return Err(invalid("invalid explorer interaction or scope"));
    }
    if sample.number <= prev.map_or(0, |s| s.number)
        || sample.viewport.iter().any(|v| !v.is_finite() || *v <= 0.)
        || (backend != Backend::AppKit
            && (!sample.submitted()
                || prev.is_some_and(|p| {
                    p.viewport.map(f32::to_bits) != sample.viewport.map(f32::to_bits)
                })))
    {
        return Err(invalid("invalid frame order, size or presentation"));
    }
    // Even the largest selection must fit in a Summary without overflow.
    let limit = u64::MAX / MAX_FRAMES as u64;
    if [
        sample.elapsed(),
        sample.allocs,
        sample.bytes,
        sample.instructions,
        sample.input_ns,
        sample.input_heap.unwrap_or_default().requests,
        sample.input_heap.unwrap_or_default().bytes,
    ]
    .iter()
    .any(|&n| n > limit)
    {
        return Err(invalid("sample counters out of range"));
    }
    for parent in Scope::ALL {
        let mut remaining = sample.ns[parent as usize];
        for &child in parent.children() {
            remaining = remaining
                .checked_sub(sample.ns[child as usize])
                .ok_or_else(|| invalid("child scopes exceed parent time"))?;
        }
    }
    Ok(())
}

/// Reserve the path up front, then consume the writer on the first close.
/// `AppKit` may exit without returning from the run loop.
pub struct Destination {
    path: std::path::PathBuf,
    file: File,
}

impl Destination {
    pub fn create(path: std::path::PathBuf) -> Result<Self, String> {
        let file = File::create_new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { path, file })
    }

    pub fn write(self, backend: Backend, history: &History) -> Result<(), String> {
        encode(&mut BufWriter::new(self.file), backend, history)
            .map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

fn encode(out: &mut impl Write, backend: Backend, history: &History) -> io::Result<()> {
    if history.samples.is_empty() || history.samples.len() > MAX_FRAMES {
        return Err(invalid("empty or oversized recording"));
    }
    serde_json::to_writer(&mut *out, &Header::new(backend, history.samples.len()))?;
    out.write_all(b"\n")?;
    let mut previous = None;
    for sample in &history.samples {
        validate(sample, previous, backend)?;
        serde_json::to_writer(&mut *out, sample)?;
        out.write_all(b"\n")?;
        previous = Some(sample);
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Outcome;

    fn fixture() -> History {
        let mut history = History::new(2);
        for number in [1, 3, 7] {
            let mut s = Sample {
                number,
                viewport: [1320., 820., 2.],
                presentation: Outcome::Submitted,
                gpu_ns: Some(number),
                ..Sample::default()
            };
            s.ns[0] = 2 * number;
            s.ns[Scope::Build as usize] = number;
            history.push(s);
        }
        history
    }

    #[test]
    fn reserve_a_new_output_before_running_and_flush_at_exit() {
        let path =
            std::env::temp_dir().join(format!("ev-ui-profiler-{}.jsonl", std::process::id()));
        let file = Destination::create(path.clone()).unwrap();
        assert!(Destination::create(path.clone()).is_err());
        assert_eq!(path.metadata().unwrap().len(), 0);
        let mut history = fixture();
        history.samples[0].presentation = Outcome::Covered;
        history.samples[1].viewport[2] = 1.5;
        file.write(Backend::AppKit, &history).unwrap();
        assert!(Destination::create(path.clone()).is_err());
        let trace = Trace::open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(trace.backend, Backend::AppKit);
        assert_eq!(trace.history.samples, history.samples);
    }

    #[test]
    fn round_trip_preserves_ring_order_and_gaps() {
        let history = fixture();
        let mut bytes = Vec::new();
        encode(&mut bytes, Backend::Metal, &history).unwrap();
        let trace = Trace::read(&bytes[..]).unwrap();
        assert_eq!(trace.backend, Backend::Metal);
        assert_eq!(trace.history.samples, history.samples);
        assert_eq!(trace.history.samples[0].number, 3);
        assert!(Trace::read(&bytes[..bytes.len() - 1]).is_err());
        bytes.push(b'\n');
        assert!(Trace::read(&bytes[..]).is_err());
    }

    #[test]
    fn bound_file_input_and_validate_scope_tree() {
        let mut line = vec![b' '; RECORD_BYTES];
        line.push(b'\n');
        assert!(Trace::read(&line[..]).is_err());
        for n in [0, MAX_FRAMES + 1] {
            let mut bad = serde_json::to_vec(&Header::new(Backend::Null, n)).unwrap();
            bad.push(b'\n');
            assert!(Trace::read(&bad[..]).is_err());
        }
        let mut serialized = Vec::new();
        encode(&mut serialized, Backend::Null, &fixture()).unwrap();
        let text = String::from_utf8(serialized).unwrap();
        for bad in [
            text.replace(VERSION, "unknown"),
            text.replacen("Paint", "Build", 1),
            text.replace("\"number\":7", "\"number\":3"),
            text.replace("Submitted", "Failed"),
        ] {
            assert!(Trace::read(bad.as_bytes()).is_err());
        }
    }

    #[test]
    fn reject_overflow_and_double_counted_scopes() {
        let history = fixture();
        let mut sample = history.samples[0];
        sample.ns[Scope::Analyze as usize] = 4;
        assert!(validate(&sample, None, Backend::Metal).is_err());
        sample.ns[Scope::Analyze as usize] = 3;
        sample.bytes = u64::MAX;
        assert!(validate(&sample, None, Backend::Metal).is_err());
        sample.bytes = 0;
        sample.viewport[0] = f32::NAN;
        assert!(validate(&sample, None, Backend::AppKit).is_err());
    }

    #[test]
    fn optional_input_costs_only_belong_to_scripted_interactions() {
        use crate::record::{Heap, Interaction};
        let mut sample = fixture().samples[0];
        sample.input_heap = Some(Heap::default());
        assert!(validate(&sample, None, Backend::Metal).is_err());
        sample.interaction = Some(Interaction::Pan);
        assert!(validate(&sample, None, Backend::ExplorerMetal).is_ok());
        sample.input_heap.as_mut().unwrap().requests = u64::MAX;
        assert!(validate(&sample, None, Backend::ExplorerMetal).is_err());
        sample.input_heap = Some(Heap {
            requests: 1,
            bytes: u64::MAX,
        });
        assert!(validate(&sample, None, Backend::ExplorerMetal).is_err());
    }

    #[test]
    fn explorer_samples_require_a_tag_and_matching_gpu_data() {
        let mut sample = fixture().samples[0];
        assert!(validate(&sample, None, Backend::ExplorerMetal).is_err());
        sample.interaction = Some(crate::record::Interaction::Hover);
        assert!(validate(&sample, None, Backend::Metal).is_err());
        assert!(validate(&sample, None, Backend::ExplorerMetal).is_ok());
        assert!(validate(&sample, None, Backend::ExplorerNull).is_err());
        sample.gpu_ns = None;
        assert!(validate(&sample, None, Backend::ExplorerMetal).is_err());
        assert!(validate(&sample, None, Backend::ExplorerNull).is_ok());
        sample.ns[Scope::Analyze as usize] = 1;
        assert!(validate(&sample, None, Backend::ExplorerNull).is_err());
    }

    #[test]
    fn comparisons_check_the_entire_viewport_history() {
        let trace = Trace {
            backend: Backend::Metal,
            history: fixture(),
        };
        let mut history = fixture();
        assert!(trace.baseline(Backend::Null, &history).is_err());
        assert!(trace.baseline(Backend::Metal, &history).is_ok());
        history.samples[1].viewport[2] = 1.5;
        assert!(trace.baseline(Backend::Metal, &history).is_err());
    }

    #[test]
    fn propagate_shutdown_write_errors() {
        struct FlushError;
        impl Write for FlushError {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("flush failed"))
            }
        }
        assert_eq!(
            encode(&mut FlushError, Backend::Null, &fixture())
                .unwrap_err()
                .to_string(),
            "flush failed"
        );
    }
}
