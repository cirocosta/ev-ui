//! 20,000 random operations on a field against a model made of a
//! `String` and two offsets: the text and the selection must agree after
//! each one, and every offset must sit on a grapheme cluster boundary.

// tests build their fixtures with plain arithmetic and formatting
#![allow(
    clippy::format_collect,
    clippy::cast_precision_loss,
    clippy::similar_names
)]

use crate::common;

use common::field::*;
use ev_host::Key;
use unicode_segmentation::UnicodeSegmentation;

/// A deterministic generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).expect("small")).expect("small")
    }
}

/// Pieces that make clusters merge and split: marks, joiners, flags,
/// emoji, CJK, wide and narrow letters, newlines.
const PIECES: [&str; 16] = [
    "a",
    "b",
    " ",
    "\u{301}",
    "e\u{301}",
    "\u{200d}",
    "\u{1f468}",
    "\u{1f469}\u{200d}\u{1f467}",
    "\u{1f1e9}",
    "\u{1f1ea}",
    "\u{4e2d}",
    "\u{6587}\u{5b57}",
    "\u{3099}",
    "\n",
    "\u{1f3fd}",
    "xyz",
];

/// The model: text and selection, with grapheme boundaries computed from
/// scratch each time.
#[derive(Clone)]
struct Model {
    text: String,
    anchor: usize,
    head: usize,
}

impl Model {
    fn boundaries(&self) -> Vec<usize> {
        let mut b: Vec<usize> = self.text.grapheme_indices(true).map(|(i, _)| i).collect();
        b.push(self.text.len());
        b
    }

    fn snap(&self, at: usize) -> usize {
        let at = at.min(self.text.len());
        self.boundaries()
            .into_iter()
            .rfind(|&b| b <= at)
            .expect("zero is a boundary")
    }

    fn prev(&self, at: usize) -> usize {
        self.boundaries()
            .into_iter()
            .rfind(|&b| b < at)
            .unwrap_or(0)
    }

    fn next(&self, at: usize) -> usize {
        self.boundaries()
            .into_iter()
            .find(|&b| b > at)
            .unwrap_or(self.text.len())
    }

    fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    fn replace(&mut self, lo: usize, hi: usize, with: &str) {
        self.text.replace_range(lo..hi, with);
        let caret = self.snap(lo + with.len());
        self.anchor = caret;
        self.head = caret;
    }

    fn insert(&mut self, text: &str) {
        let (lo, hi) = self.range();
        self.replace(lo, hi, text);
    }

    fn step(&mut self, forward: bool, extend: bool) {
        let (lo, hi) = self.range();
        if !extend && lo != hi {
            let at = if forward { hi } else { lo };
            self.anchor = at;
            self.head = at;
            return;
        }
        self.head = if forward {
            self.next(self.head)
        } else {
            self.prev(self.head)
        };
        if !extend {
            self.anchor = self.head;
        }
    }

    fn delete(&mut self, forward: bool) {
        let (lo, hi) = self.range();
        if lo != hi {
            self.replace(lo, hi, "");
            return;
        }
        let (a, b) = if forward {
            (self.head, self.next(self.head))
        } else {
            (self.prev(self.head), self.head)
        };
        self.replace(a, b, "");
    }
}

#[test]
fn twenty_thousand_random_operations_agree_with_the_model() {
    let mut f = Field::new();
    f.focus();
    let mut model = Model {
        text: String::new(),
        anchor: 0,
        head: 0,
    };
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for step in 0..20_000 {
        let what;
        match rng.below(12) {
            0..=3 => {
                let mut text = String::new();
                for _ in 0..=rng.below(3) {
                    text.push_str(PIECES[rng.below(PIECES.len())]);
                }
                what = format!("insert {text:?}");
                f.type_text(&text);
                model.insert(&text);
            }
            4 => {
                what = "left".to_owned();
                f.key(Key::Left);
                model.step(false, false);
            }
            5 => {
                what = "right".to_owned();
                f.key(Key::Right);
                model.step(true, false);
            }
            6 => {
                what = "shift-left".to_owned();
                f.key_with(Key::Left, SHIFT);
                model.step(false, true);
            }
            7 => {
                what = "shift-right".to_owned();
                f.key_with(Key::Right, SHIFT);
                model.step(true, true);
            }
            8 => {
                what = "backspace".to_owned();
                f.key(Key::Backspace);
                model.delete(false);
            }
            9 => {
                what = "delete".to_owned();
                f.key(Key::Delete);
                model.delete(true);
            }
            10 => {
                // any offsets at all: the field moves them to boundaries
                let a = rng.below(model.text.len() + 4);
                let b = rng.below(model.text.len() + 4);
                what = format!("select {a} {b}");
                f.state.borrow_mut().select(a, b);
                f.send(ev_host::Event::Visibility(true));
                model.anchor = model.snap(a);
                model.head = model.snap(b);
            }
            _ => {
                // keep the text from growing without end
                if model.text.len() > 400 {
                    what = "select all, delete".to_owned();
                    f.shortcut('a', META);
                    f.key(Key::Backspace);
                    model.anchor = 0;
                    model.head = model.text.len();
                    model.delete(false);
                } else {
                    what = "select all".to_owned();
                    f.shortcut('a', META);
                    model.anchor = 0;
                    model.head = model.text.len();
                }
            }
        }
        assert_eq!(f.text(), model.text, "step {step}: {what}");
        assert_eq!(
            f.selection(),
            (model.anchor, model.head),
            "step {step}: {what}"
        );
        let bounds = model.boundaries();
        let (a, h) = f.selection();
        assert!(
            bounds.contains(&a) && bounds.contains(&h),
            "step {step}: {what}: ({a}, {h}) is not on a cluster boundary of {:?}",
            f.text()
        );
    }
}
