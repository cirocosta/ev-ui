//! processed profiles store one row per call path, with the parent first.
use super::{Reader, StackId, SymbolId, column, each, values};
use crate::profile::{MAX_STACKS, MAX_SYMBOLS};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{borrow::Cow, fmt::Write};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tables<'a> {
    #[serde(borrow)]
    pub string_array: Option<&'a RawValue>,
    #[serde(borrow)]
    sources: Option<Names<'a>>,
    #[serde(borrow)]
    resource_table: Option<Names<'a>>,
    #[serde(borrow)]
    func_table: Option<Functions<'a>>,
    #[serde(borrow)]
    frame_table: Option<Frames<'a>>,
    #[serde(borrow)]
    stack_table: Option<Stacks<'a>>,
}

#[derive(Deserialize)]
struct Names<'a> {
    length: usize,
    #[serde(borrow, alias = "filename")]
    name: &'a RawValue,
}

fn names(table: Option<&Names<'_>>) -> Result<Vec<u32>, String> {
    let Some(table) = table else {
        return Ok(Vec::new());
    };
    if table.length > MAX_SYMBOLS {
        return Err("too many Firefox resources or sources".into());
    }
    values(table.name, table.length)
}

// the string table may contain large screenshots. borrow unescaped entries.
#[derive(Deserialize)]
#[serde(transparent)]
struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

pub(super) struct Strings<'a> {
    text: Vec<Text<'a>>,
    sources: Vec<u32>,
}

impl Strings<'_> {
    pub fn get(&self, index: u32) -> Result<&str, String> {
        self.text
            .get(index as usize)
            .filter(|s| s.0.len() <= 64 * 1024)
            .map(|s| s.0.as_ref())
            .ok_or_else(|| "invalid Firefox string index or oversized label".into())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Functions<'a> {
    length: usize,
    #[serde(borrow)]
    name: &'a RawValue,
    #[serde(borrow)]
    flags: Option<&'a RawValue>,
    #[serde(borrow)]
    resource: Option<&'a RawValue>,
    #[serde(borrow)]
    file_name: Option<&'a RawValue>,
    #[serde(borrow)]
    source: Option<&'a RawValue>,
    #[serde(borrow)]
    line_number: Option<&'a RawValue>,
    #[serde(borrow)]
    column_number: Option<&'a RawValue>,
}

impl Functions<'_> {
    fn resolve(
        &self,
        strings: &Strings,
        resources: &[u32],
        reader: &mut Reader,
    ) -> Result<Vec<SymbolId>, String> {
        if self.length > MAX_SYMBOLS {
            return Err("too many Firefox functions".into());
        }
        let optional = |raw: Option<&RawValue>| -> Result<Vec<Option<i32>>, String> {
            Ok(raw
                .map(|raw| values(raw, self.length))
                .transpose()?
                .unwrap_or_default())
        };
        let flags = self
            .flags
            .map(|raw| values::<u8>(raw, self.length))
            .transpose()?;
        let resources_by_func = optional(self.resource)?;
        let files = optional(self.file_name)?;
        let sources = optional(self.source)?;
        let lines = optional(self.line_number)?;
        let columns = optional(self.column_number)?;
        let mut symbols = Vec::new();
        let mut detail = String::new();
        column(self.name, self.length, |i, id| {
            let name = strings.get(id)?;
            reader.unresolved = reader.unresolved
                || name.strip_prefix("0x").is_some_and(|hex| {
                    !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
                });

            // v75 uses FuncFlag bits to distinguish a real index 0 from
            // padding. older profiles use null or -1 for missing entries.
            let field = |column: &[Option<i32>], flag: u8| {
                if flags.as_ref().is_some_and(|flags| flags[i] & flag == 0) {
                    return None;
                }
                u32::try_from(column.get(i).copied().flatten()?).ok()
            };
            let resource = field(&resources_by_func, 1 << 2)
                .map(|idx| {
                    strings.get(
                        *resources
                            .get(idx as usize)
                            .ok_or("invalid Firefox resource index")?,
                    )
                })
                .transpose()?;
            let file = if let Some(source) = field(&sources, 1 << 3) {
                Some(
                    *strings
                        .sources
                        .get(source as usize)
                        .ok_or("invalid Firefox source index")?,
                )
            } else {
                field(&files, 1 << 3)
            };
            detail.clear();
            if let Some(resource) = resource {
                detail.push_str(resource);
            }
            if let Some(file) = file {
                if !detail.is_empty() {
                    detail.push_str(" · ");
                }
                detail.push_str(strings.get(file)?);
                if let Some(line) = field(&lines, 1 << 4) {
                    write!(detail, ":{line}").unwrap();
                    if let Some(col) = field(&columns, 1 << 5) {
                        write!(detail, ":{col}").unwrap();
                    }
                }
            }
            symbols.push(reader.symbol(name, "", &detail)?);
            Ok(())
        })?;
        Ok(symbols)
    }
}

#[derive(Deserialize)]
struct Frames<'a> {
    length: usize,
    #[serde(borrow)]
    func: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stacks<'a> {
    length: usize,
    #[serde(borrow)]
    frame: &'a RawValue,
    #[serde(borrow)]
    prefix: Option<&'a RawValue>,
    #[serde(borrow)]
    prefix_offset: Option<&'a RawValue>,
}

impl Tables<'_> {
    pub fn strings(&self) -> Result<Strings<'_>, String> {
        let mut text = Vec::new();
        if let Some(raw) = self.string_array {
            each(raw.get().as_bytes(), "Firefox strings", |s| {
                if text.len() == MAX_STACKS {
                    return Err("too many Firefox strings".into());
                }
                text.push(s);
                Ok(())
            })?;
        }
        Ok(Strings {
            text,
            sources: names(self.sources.as_ref())?,
        })
    }

    pub fn resolve(
        &self,
        strings: &Strings,
        reader: &mut Reader,
    ) -> Result<Option<Vec<StackId>>, String> {
        let Some(stacks) = &self.stack_table else {
            return Ok(None);
        };
        let frames = self
            .frame_table
            .as_ref()
            .ok_or("missing Firefox frame table")?;
        let funcs = self
            .func_table
            .as_ref()
            .ok_or("missing Firefox function table")?;
        if stacks.length > MAX_STACKS || frames.length > MAX_STACKS {
            return Err("too many Firefox stacks or frames".into());
        }
        let funcs = funcs.resolve(strings, &names(self.resource_table.as_ref())?, reader)?;
        let mut symbols = Vec::new();
        column(frames.func, frames.length, |_, index: usize| {
            symbols.push(*funcs.get(index).ok_or("invalid Firefox function index")?);
            Ok(())
        })?;
        let prefix = stacks
            .prefix
            .xor(stacks.prefix_offset)
            .ok_or("expected Firefox prefix or prefixOffset")?;
        let prefixes = values::<Option<u32>>(prefix, stacks.length)?;
        let mut paths = Vec::new();
        column(stacks.frame, stacks.length, |i, frame: usize| {
            // v66+ encodes the distance back to the caller, with zero for roots.
            let parent = match (stacks.prefix_offset, prefixes[i].map(|p| p as usize)) {
                (None, None) | (Some(_), Some(0)) => StackId::ROOT,
                (None, Some(p)) => *paths.get(p).ok_or("invalid Firefox stack prefix")?,
                (Some(_), Some(offset)) if offset <= i => paths[i - offset],
                _ => return Err("invalid Firefox stack offset".into()),
            };
            let symbol = *symbols.get(frame).ok_or("invalid Firefox frame index")?;
            paths.push(reader.builder.push(parent, symbol)?);
            Ok(())
        })?;
        Ok(Some(paths))
    }
}
