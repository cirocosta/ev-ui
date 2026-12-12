//! A JSON dump of the laid-out frame on screen, for measuring spacing
//! and alignment with tools outside the process (`scripts/desk-layout.py`).
//!
//! Nothing here runs unless the owner asks for the dump: the frame path
//! never calls it and keeps no counters for it.
//!
//! The dump is one object: `window` (width and height), `scale`, and
//! `nodes`, an array in declaration order. Every node has `i` (its index),
//! `parent` (the declaring parent's index, -1 for the root), `id` (hex of
//! the id hash; ids are hashes, so there are no names), `kind`, `name`
//! (the label or caption, truncated to 80 characters, when the node has
//! one), `rect` (`[x, y, w, h]` in window points), `padding`
//! (`[left, top, right, bottom]`), `gap`, `dir` (`row` or `column`) and
//! `flags` (any of `hit`, `focus`, `clip`, `scroll`, `float`). A scrolled
//! node also has `scroll` (the applied offset and the content extent). A
//! node whose rectangle is cut by an ancestor's clip also has `cut`. A
//! text node has `text`: its content, the first line's `baseline`
//! (absolute, in window points), `size`, `line_height` and `lines`.
//!
//! With tracing on (`Ui::set_trace`) the nodes of the table are followed
//! by what the virtual lists painted, which are not nodes of the table.
//! Each of these has `surface`, the index of the node the list fills, and
//! `parent`: a `row` has the surface node as its parent, with `name` (its
//! kind and the start of its text); what it painted has the row. The
//! kinds are `text` (one line: `baseline`, `size`, `line_height`, and an
//! empty `text`, since the content belongs to the row), `box`, `icon` and
//! `image`. A row is laid out as a column: its children are sorted from
//! top to bottom. Only what intersects the surface's viewport is listed,
//! and a row that reaches past it has `cut`.

use std::fmt::Write;

use ev_draw::geom::Rect;

use crate::node::{Table, flag};
use crate::style::{Direction, Role};
use crate::text_cache::TextCache;
use crate::trace::TraceSurface;
use ev_draw::chunk::MarkKind;

/// Longest text kept in the dump, in characters.
const TEXT_LIMIT: usize = 80;

fn kind(role: Role, is_text: bool) -> &'static str {
    match role {
        Role::None if is_text => "text",
        Role::None => "container",
        Role::Button => "button",
        Role::Label => "text",
        Role::Tab => "tab",
        Role::TextField => "textfield",
        Role::SecureTextField => "securetextfield",
        Role::List => "list",
        Role::ListItem => "listitem",
        Role::Menu => "menu",
        Role::MenuItem => "menuitem",
        Role::Dialog => "dialog",
        Role::Image => "image",
        Role::Group => "group",
    }
}

fn num(out: &mut String, v: f32) {
    let v = if v.is_finite() { v } else { 0.0 };
    let _ = write!(out, "{v}");
}

fn quad(out: &mut String, a: [f32; 4]) {
    out.push('[');
    for (k, v) in a.into_iter().enumerate() {
        if k > 0 {
            out.push(',');
        }
        num(out, v);
    }
    out.push(']');
}

fn string(out: &mut String, s: &str) {
    out.push('"');
    for (n, c) in s.chars().enumerate() {
        if n == TEXT_LIMIT {
            out.push('\u{2026}');
            break;
        }
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn rect4(r: Rect) -> [f32; 4] {
    [r.x, r.y, r.w, r.h]
}

/// Writes the frame in `t` as JSON into `out`.
pub(crate) fn write(
    t: &Table,
    texts: &TextCache,
    surfaces: &[TraceSurface],
    scale: f32,
    out: &mut String,
) {
    let (width, height) = t
        .hot
        .first()
        .map_or((0.0, 0.0), |_| (t.size[0][0], t.size[0][1]));
    out.push_str("{\"window\":[");
    num(out, width);
    out.push(',');
    num(out, height);
    out.push_str("],\"scale\":");
    num(out, scale);
    out.push_str(",\"nodes\":[");
    for i in 0..t.len() {
        if i > 0 {
            out.push(',');
        }
        node(t, texts, i, out);
    }
    let mut next = t.len();
    for surface in surfaces {
        next = surface_nodes(t, surface, next, out);
    }
    out.push_str("\n]}\n");
}

fn node(t: &Table, texts: &TextCache, i: usize, out: &mut String) {
    let decl = &t.decl[i];
    let style = t.style(i);
    let is_text = t.has(i, flag::TEXT);
    let parent = if decl.parent == crate::node::NONE {
        -1
    } else {
        i64::from(decl.parent)
    };
    let _ = write!(
        out,
        "\n{{\"i\":{i},\"parent\":{parent},\"id\":\"{:016x}\",\"kind\":\"{}\"",
        decl.id.raw(),
        kind(decl.role, is_text),
    );
    let label = t.label(i);
    if !label.is_empty() && !is_text {
        out.push_str(",\"name\":");
        string(out, label);
    }
    let rect = t.rect(i);
    out.push_str(",\"rect\":");
    quad(out, rect4(rect));
    let pad = style.padding;
    out.push_str(",\"padding\":");
    quad(out, [pad.left, pad.top, pad.right, pad.bottom]);
    out.push_str(",\"gap\":");
    num(out, style.gap);
    out.push_str(",\"dir\":\"");
    out.push_str(match style.direction {
        Direction::Row => "row",
        Direction::Column => "column",
    });
    out.push_str("\",\"flags\":[");
    let mut first = true;
    for (bit, name) in [
        (flag::HIT, "hit"),
        (flag::FOCUS, "focus"),
        (flag::CLIP, "clip"),
        (flag::SCROLL, "scroll"),
        (flag::FLOAT, "float"),
    ] {
        if t.has(i, bit) {
            if !first {
                out.push(',');
            }
            first = false;
            let _ = write!(out, "\"{name}\"");
        }
    }
    out.push(']');
    if let Some(sc) = t.scroll_of(i) {
        out.push_str(",\"scroll\":[");
        num(out, sc.offset);
        out.push(',');
        num(out, sc.content);
        out.push(']');
    }
    let clip = t.clip[i];
    if rect.x < clip.x - 0.01
        || rect.y < clip.y - 0.01
        || rect.x + rect.w > clip.x + clip.w + 0.01
        || rect.y + rect.h > clip.y + clip.h + 0.01
    {
        out.push_str(",\"cut\":");
        quad(out, rect4(clip));
    }
    if is_text && decl.label != crate::node::NONE {
        let slot = t.labels[decl.label as usize].slot;
        let (shaped, lines) = texts.parts(slot);
        out.push_str(",\"text\":");
        string(out, label);
        if let (Some(line), Some(g)) = (lines.lines.first(), shaped.glyphs().first()) {
            let st = shaped.style(g.run);
            out.push_str(",\"baseline\":");
            num(out, rect.y + line.baseline);
            out.push_str(",\"size\":");
            num(out, st.size);
            out.push_str(",\"line_height\":");
            num(out, st.line_height);
            let _ = write!(out, ",\"lines\":{}", lines.lines.len());
        }
    }
    out.push('}');
}

/// One node of a surface's rows. `kind` is its own; `text` is the extra
/// fields of a text line.
fn traced(out: &mut String, at: (usize, usize, usize), id: u64, kind: &str, rect: Rect) {
    let (i, parent, surface) = at;
    let _ = write!(
        out,
        ",\n{{\"i\":{i},\"parent\":{parent},\"surface\":{surface},\"id\":\"{id:016x}\",\"kind\":\"{kind}\""
    );
    out.push_str(",\"rect\":");
    quad(out, rect4(rect));
    out.push_str(",\"padding\":[0,0,0,0],\"gap\":0,\"dir\":\"column\",\"flags\":[]");
}

/// Appends a surface's rows; returns the next free node index.
fn surface_nodes(t: &Table, surface: &TraceSurface, first: usize, out: &mut String) -> usize {
    let parent = t.find(surface.node).unwrap_or(0);
    let view = surface.viewport;
    let inside = |r: Rect| !r.intersect(view).is_empty();
    let mut next = first;
    for row in &surface.rows {
        let row_at = next;
        next += 1;
        traced(out, (row_at, parent, parent), row.id, "row", row.rect);
        out.push_str(",\"name\":");
        string(out, &row.name);
        if !(row.rect.x >= view.x - 0.01
            && row.rect.y >= view.y - 0.01
            && row.rect.x + row.rect.w <= view.x + view.w + 0.01
            && row.rect.y + row.rect.h <= view.y + view.h + 0.01)
        {
            out.push_str(",\"cut\":");
            quad(out, rect4(view));
        }
        out.push('}');
        // top to bottom, then left to right
        let mut kids: Vec<(Rect, Option<&crate::trace::TraceText>, &str)> = Vec::new();
        for text in &row.texts {
            kids.push((text.rect, Some(text), "text"));
        }
        for mark in &row.marks {
            let kind = match mark.kind {
                MarkKind::Box => "box",
                MarkKind::Icon => "icon",
                MarkKind::Image => "image",
            };
            kids.push((mark.rect, None, kind));
        }
        kids.sort_by(|a, b| {
            (a.0.y, a.0.x)
                .partial_cmp(&(b.0.y, b.0.x))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for (rect, text, kind) in kids {
            if !inside(rect) {
                continue;
            }
            traced(out, (next, row_at, parent), row.id, kind, rect);
            next += 1;
            if let Some(text) = text {
                out.push_str(",\"text\":\"\",\"baseline\":");
                num(out, text.baseline);
                out.push_str(",\"size\":");
                num(out, text.size);
                out.push_str(",\"line_height\":");
                num(out, text.line_height);
                out.push_str(",\"lines\":1");
            }
            out.push('}');
        }
    }
    next
}
