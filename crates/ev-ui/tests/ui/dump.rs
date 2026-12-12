//! `Driver::layout_json`: rectangles, padding, gap and baseline of a
//! small tree, with the fixed shaper (size 10: 6 wide, 12 high).

use crate::common;

use common::Rig;
use ev_draw::color::Paint;
use ev_draw::text::{FontId, TextStyle};
use ev_ui::{Edges, Id, Sizing, Style};

const OUTER: Id = Id::new("outer");
const INNER: Id = Id::new("inner");
const TITLE: Id = Id::new("title");

/// The value of `"key":` in a node line, up to its closing bracket or
/// the next comma.
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    let at = line.find(&format!("\"{key}\":")).expect(key) + key.len() + 3;
    let rest = &line[at..];
    if rest.starts_with('[') {
        &rest[..=rest.find(']').unwrap()]
    } else {
        &rest[..rest.find([',', '}']).unwrap()]
    }
}

#[test]
fn dump_has_rectangles_padding_gap_and_baseline() {
    let rig = Rig::new(200.0, 100.0, 1.0, |ui| {
        let style = Style::column()
            .size(Sizing::Fixed(120.0), Sizing::Fixed(60.0))
            .padding(Edges {
                left: 8.0,
                top: 4.0,
                right: 6.0,
                bottom: 2.0,
            })
            .gap(5.0);
        ui.container(OUTER, &style, |ui| {
            let text = TextStyle {
                font: FontId(0),
                size: 10.0,
                line_height: 12.0,
                paint: Paint::indexed(3),
                underline: false,
                strike: false,
                background: None,
            };
            ui.label(TITLE, "he said \"hi\"", &text, false);
            ui.container(
                INNER,
                &Style::row().size(Sizing::Fixed(10.0), Sizing::Fixed(10.0)),
                |_| {},
            );
        });
    });
    let json = rig.driver().layout_json();
    let lines: Vec<&str> = json.lines().filter(|l| l.starts_with("{\"i\"")).collect();
    let outer = lines
        .iter()
        .find(|l| l.contains("[0,0,120,60]"))
        .expect("outer");
    assert_eq!(field(outer, "padding"), "[8,4,6,2]");
    assert_eq!(field(outer, "gap"), "5");
    assert_eq!(field(outer, "dir"), "\"column\"");
    let text = lines
        .iter()
        .find(|l| l.contains("\"kind\":\"text\""))
        .expect("text");
    assert_eq!(field(text, "rect"), "[8,4,72,12]");
    let baseline: f32 = field(text, "baseline").parse().unwrap();
    assert!(baseline > 4.0 && baseline <= 16.0, "baseline {baseline}");
    assert_eq!(field(text, "size"), "10");
    assert_eq!(field(text, "line_height"), "12");
    assert!(text.contains("\"text\":\"he said \\\"hi\\\"\""));
    // the inner box sits under the text after the gap: 4 + 12 + 5
    let inner = lines
        .iter()
        .find(|l| l.contains("[8,21,10,10]"))
        .expect("inner");
    assert_eq!(field(inner, "parent"), "1");
}
