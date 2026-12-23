//! Trace Event JSON. synchronous events use the trace clock (ts/dur), never tts/tdur.
use super::{cpu, decode, each, nanos, spans::Thread};
use crate::profile::{Builder, Draw, MAX_RECORDS, Profile, SymbolId};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::value::RawValue;
use std::{borrow::Cow, collections::BTreeMap};

const MAX_GROUPS: usize = 16_384;
type Key = (i64, i64);

#[derive(Deserialize)]
struct Event<'a> {
    ph: char,
    #[serde(default)]
    pid: i64,
    #[serde(default)]
    tid: i64,
    #[serde(default, borrow)]
    name: Cow<'a, str>,
    #[serde(default, borrow)]
    cat: Cow<'a, str>,
    #[serde(borrow)]
    ts: Option<&'a RawValue>,
    #[serde(borrow)]
    dur: Option<&'a RawValue>,
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    #[serde(borrow)]
    args: Option<&'a RawValue>,
}

impl Event<'_> {
    fn timestamp(&self) -> Result<u64, String> {
        nanos(self.ts.ok_or("missing Chrome event ts")?)
    }

    fn symbol(&self, builder: &mut Builder) -> Result<SymbolId, String> {
        let name = if self.name.trim().is_empty() {
            "(unnamed)"
        } else {
            &self.name
        };
        builder.symbol(name, &self.cat)
    }
}

#[derive(Default)]
struct Names {
    processes: BTreeMap<i64, String>,
    threads: BTreeMap<Key, String>,
}

impl Names {
    fn metadata(&mut self, event: &Event<'_>) -> Result<(), String> {
        #[derive(Deserialize)]
        struct Metadata {
            name: Option<String>,
        }
        if !matches!(&*event.name, "process_name" | "thread_name") {
            return Ok(());
        }
        let Some(args) = event.args else {
            return Ok(());
        };
        let data: Metadata = decode(args.get().as_bytes(), "Chrome thread metadata")?;
        if let Some(name) = data.name.filter(|name| !name.trim().is_empty()) {
            if name.len() > 4096 {
                return Err("Chrome thread or process name too long".into());
            }
            if event.name == "thread_name" {
                self.threads.insert((event.pid, event.tid), name);
            } else {
                self.processes.insert(event.pid, name);
            }
            if self.threads.len() + self.processes.len() > MAX_GROUPS {
                return Err("too much Chrome thread metadata".into());
            }
        }
        Ok(())
    }

    fn label(&self, key: Key) -> String {
        let (pid, tid) = key;
        let process = self.processes.get(&pid).map_or("Process", String::as_str);
        let thread = self.threads.get(&key).map_or("Thread", String::as_str);
        format!("{thread} {tid} · {process} {pid}")
    }
}

#[derive(Default)]
struct Session<'a> {
    head: Option<(Key, u64)>,
    chunks: Vec<(u64, &'a RawValue)>,
}

// the dispatch arguments written by selection_measure/chrome.rs.
#[derive(Deserialize)]
struct Args {
    target_ns: i64,
    interval_ns: u64,
    serial: Option<u64>,
    presented_ns: Option<i64>,
    skipped: bool,
    #[serde(default)]
    repeats: Option<bool>,
    dropped: bool,
    // newer writers add a cause to every draw, and a next request when
    // the draw asked for the following frame.
    #[serde(default)]
    cause: Option<IgnoredAny>,
    #[serde(default)]
    next: Option<IgnoredAny>,
}

#[derive(Default)]
struct Trace<'a> {
    names: Names,
    threads: BTreeMap<Key, Thread>,
    profiles: BTreeMap<(i64, &'a str), Session<'a>>,
    standalone: Vec<(Key, u64, &'a RawValue)>,
    events: usize,
    unsupported: usize,
    // the first dispatch marker names the thread of the draws. a marker
    // that is not a complete draw on that thread makes the table unsafe:
    // a table with holes would report false gaps.
    rows: Vec<Draw>,
    draw_thread: Option<Key>,
    bare: usize,
}

impl<'a> Trace<'a> {
    fn dispatch(&mut self, key: Key, event: &Event<'a>, at: u64) {
        let thread = *self.draw_thread.get_or_insert(key);
        let args = event
            .args
            .and_then(|args| serde_json::from_str::<Args>(args.get()).ok());
        match (args, i64::try_from(at)) {
            (Some(args), Ok(dispatch)) if key == thread => self.rows.push(Draw {
                dispatch,
                target: args.target_ns,
                interval: args.interval_ns,
                serial: args.serial,
                presented: args.presented_ns,
                render_end: None,
                skipped: args.skipped,
                repeats: args.repeats,
                dropped: args.dropped,
                next: args.cause.map(|_| args.next.is_some()),
            }),
            _ => self.bare += 1,
        }
    }

    // the render span that follows a dispatch marker belongs to its draw.
    fn render(&mut self, key: Key, at: u64, end: u64) {
        if Some(key) != self.draw_thread {
            return;
        }
        if let Some(row) = self.rows.last_mut()
            && row.render_end.is_none()
            && i64::try_from(at).is_ok_and(|at| at >= row.dispatch)
        {
            row.render_end = i64::try_from(end).ok();
        }
    }

    fn event(&mut self, builder: &mut Builder, event: &Event<'a>) -> Result<(), String> {
        self.events += 1;
        if self.events > MAX_RECORDS {
            return Err("too many Chrome trace events".into());
        }
        let key = (event.pid, event.tid);
        match (event.ph, event.name.as_ref()) {
            ('M', _) => self.names.metadata(event)?,
            ('P', "Profile" | "ProfileChunk") => {
                let id = event.id.ok_or("missing Chrome CPU profile id")?.get();
                if id.len() > 256 || (!id.starts_with('"') && id.parse::<u64>().is_err()) {
                    return Err("invalid Chrome CPU profile id".into());
                }
                let session = self.profiles.entry((event.pid, id)).or_default();
                if event.name == "Profile" {
                    if session.head.replace((key, event.timestamp()?)).is_some() {
                        return Err("duplicate Chrome CPU profile id".into());
                    }
                } else {
                    session.chunks.push((
                        event.timestamp()?,
                        event.args.ok_or("missing ProfileChunk args")?,
                    ));
                }
            }
            ('P' | 'X' | 'I', "CpuProfile") => {
                self.standalone.push((
                    key,
                    event.timestamp()?,
                    event.args.ok_or("missing CpuProfile args")?,
                ));
            }
            ('X', _) => {
                let (at, end) = super::interval(
                    event.ts.ok_or("missing Chrome event ts")?,
                    event.dur.ok_or("missing Chrome X event dur")?,
                )?;
                self.threads.entry(key).or_default().interval(
                    at,
                    end,
                    self.events,
                    event.symbol(builder)?,
                );
                if event.name == "render" {
                    self.render(key, at, end);
                }
            }
            ('B' | 'E' | 'i' | 'I' | 'R', _) => {
                let thread = self.threads.entry(key).or_default();
                let at = event.timestamp()?;
                let order = self.events;
                match event.ph {
                    'E' => thread.boundary(at, order, None),
                    'B' => thread.boundary(at, order, Some(event.symbol(builder)?)),
                    _ => thread.interval(at, at, order, event.symbol(builder)?),
                }
                if matches!(event.ph, 'i' | 'I') && event.name.ends_with(" dispatch") {
                    self.dispatch(key, event, at);
                }
            }
            _ => self.unsupported += 1,
        }
        if self.threads.len() + self.profiles.len() + self.standalone.len() > MAX_GROUPS {
            return Err("too many Chrome threads or CPU profiles".into());
        }
        Ok(())
    }

    fn emit(self, mut builder: Builder) -> Result<Profile, String> {
        let mut unmatched = 0;
        let mut extra = 0;
        for (key, thread) in self.threads {
            let (missing, crossings) = thread.emit(&mut builder, &self.names.label(key))?;
            unmatched += missing;
            extra += crossings;
        }
        let mut incomplete = 0;
        for ((_, id), session) in self.profiles {
            if let Some((key, start)) = session.head {
                let label = format!("{} · CPU {}", self.names.label(key), id.trim_matches('"'));
                if cpu::chunks(&mut builder, &label, start, session.chunks)? {
                    continue;
                }
            }
            incomplete += 1;
        }
        for (key, start, args) in self.standalone {
            let label = format!("{} · CPU", self.names.label(key));
            if !cpu::standalone(&mut builder, &cpu::embedded(args)?, &label, start)? {
                incomplete += 1;
            }
        }
        if self.bare == 0 {
            builder.draws(self.rows)?;
        } else if !self.rows.is_empty() {
            builder.note(format!(
                "Skipped the presentation table: dispatch markers without frame arguments or on another thread ({})",
                self.bare
            ));
        }
        for (count, note) in [
            (self.unsupported, "Skipped events with unsupported phases"),
            (unmatched, "Skipped unpaired B/E events"),
            (extra, "Additional tracks for crossing durations"),
            (incomplete, "Skipped incomplete or empty CPU profiles"),
        ] {
            if count != 0 {
                builder.note(format!("{note} ({count})"));
            }
        }
        builder.finish()
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Profile, String> {
    let mut builder = Builder::new("Chrome Trace");
    let mut trace = Trace::default();
    each(bytes, "Chrome trace events", |event| {
        trace.event(&mut builder, &event)
    })?;
    trace.emit(builder)
}
