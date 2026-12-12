//! The font table: requests resolved through CoreText, fonts that
//! CoreText chose for fallback, and sized copies of both.

use std::collections::VecDeque;
use std::ptr::{self, NonNull};

use objc2_core_foundation::{
    CFArray, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGFloat, Type,
};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontManagerCreateFontDescriptorsFromData, CTFontSymbolicTraits,
    CTFontUIFontType, kCTFontAttributeName, kCTFontFamilyNameAttribute, kCTFontSymbolicTrait,
    kCTFontTraitsAttribute, kCTFontWeightTrait,
};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use crate::geom::Rect;
use crate::text::{FontError, FontId, FontMetrics, LineMetrics};

/// The size fonts are kept at; copies for other sizes derive from it.
const REF_SIZE: CGFloat = 16.0;
/// Sized copies kept; the cache starts over when it is full, which is
/// cheap because a copy takes microseconds and a UI uses a few sizes.
const MAX_SIZED: usize = 1024;
/// run fonts remembered by address, oldest replaced first.
const MAX_SEEN: usize = 2048;
/// The key CoreText's private design trait uses (what `AppKit` sets for the
/// monospaced system font), with its value for SF Mono.
const DESIGN_KEY: &str = "NSCTFontUIFontDesignTrait";
const DESIGN_MONO: &str = "NSCTFontUIFontDesignMonospaced";

/// A font at one size with what shaping and drawing need from it.
#[derive(Clone)]
pub(super) struct Sized {
    pub font: CFRetained<CTFont>,
    /// `{kCTFontAttributeName: font}`, made once so shaping does not.
    pub attrs: CFRetained<CFDictionary>,
    /// Glyphs carry their own colors (emoji).
    pub color: bool,
}

/// A face registered from data: private to this shaper, never installed.
struct Face {
    /// Lowercase, as requests are compared.
    family: Box<str>,
    weight: u16,
    italic: bool,
    postscript: String,
    /// At `REF_SIZE`.
    font: CFRetained<CTFont>,
}

struct Entry {
    /// At `REF_SIZE`.
    font: CFRetained<CTFont>,
    metrics: FontMetrics,
    lines: LineMetrics,
    color: bool,
}

#[derive(Default)]
struct Table {
    entries: Vec<Entry>,
    /// left, top, right and bottom distances from the pen in em.
    /// includes fallback faces as soon as shaping identifies them.
    overhang: [CGFloat; 4],
    /// Faces given to `register_data`; a request for their family takes
    /// the best of them, as the old viewer's matching does.
    faces: Vec<Face>,
    /// family -> (weight, italic, id) for the requests made so far.
    requests: FxHashMap<Box<str>, Vec<(u16, bool, FontId)>>,
    /// Fonts at `REF_SIZE` by CoreText's own equality, so two requests for
    /// one font, or a fallback seen twice, share an id.
    by_font: FxHashMap<CFRetained<CTFont>, FontId>,
}

/// CoreText can return a new address for each fallback run. keep
/// this shortcut separate from the table that assigns stable ids.
#[derive(Default)]
struct Seen {
    fonts: FxHashMap<usize, (FontId, CFRetained<CTFont>)>,
    order: VecDeque<usize>,
}

/// Every font a shaper knows. Not `Sync` by itself: see the impl on
/// `CoreTextShaper`.
pub(super) struct Fonts {
    table: RwLock<Table>,
    sized: RwLock<FxHashMap<(u16, u32), Sized>>,
    seen: RwLock<Seen>,
}

impl Fonts {
    /// A table whose font 0 is the regular system UI font, the fallback
    /// for every unknown id.
    pub fn new() -> Self {
        let fonts = Self {
            table: RwLock::new(Table::default()),
            sized: RwLock::new(FxHashMap::default()),
            seen: RwLock::new(Seen::default()),
        };
        let system = resolve("system-ui", 400, false);
        register(&mut fonts.table.write(), system);
        fonts
    }

    pub fn font(&self, family: &str, weight: u16, italic: bool) -> FontId {
        if let Some(id) = self.lookup(family, weight, italic) {
            return id;
        }
        // CoreText runs outside the lock; a racing thread may do the same
        // work, and the first to insert wins.
        let font = {
            let table = self.table.read();
            registered(&table.faces, family, weight, italic)
        }
        .unwrap_or_else(|| resolve(family, weight, italic));
        let mut table = self.table.write();
        if let Some(&(_, _, id)) = table
            .requests
            .get(family)
            .and_then(|v| v.iter().find(|r| r.0 == weight && r.1 == italic))
        {
            return id;
        }
        let id = register(&mut table, font);
        table
            .requests
            .entry(family.into())
            .or_default()
            .push((weight, italic, id));
        id
    }

    /// Makes the faces in a font file (a collection may hold several)
    /// known by their own family names. CoreText reads the data for this
    /// process only; nothing is installed or written.
    pub fn register_data(&self, bytes: &[u8]) -> Result<(), FontError> {
        let data = CFData::from_bytes(bytes);
        // SAFETY: a live CFData; the answer is an array of descriptors,
        // empty for data CoreText cannot read.
        let array = unsafe { CTFontManagerCreateFontDescriptorsFromData(&data) };
        // SAFETY: the documented contents of the array are descriptors.
        let array = unsafe { CFRetained::cast_unchecked::<CFArray<CTFontDescriptor>>(array) };
        let mut found = Vec::new();
        for descriptor in array.iter() {
            // SAFETY: a live descriptor made from font data, and a null
            // matrix, which is the identity.
            let font = unsafe { CTFont::with_font_descriptor(&descriptor, REF_SIZE, ptr::null()) };
            found.push(face(font));
        }
        if found.is_empty() {
            return Err(FontError("CoreText cannot read this font data".into()));
        }
        let mut table = self.table.write();
        let mut added = false;
        for face in found {
            if table.faces.iter().any(|f| f.postscript == face.postscript) {
                continue;
            }
            table.faces.push(face);
            added = true;
        }
        if added {
            // requests made before may have fallen back to the system font
            table.requests.clear();
        }
        Ok(())
    }

    fn lookup(&self, family: &str, weight: u16, italic: bool) -> Option<FontId> {
        let table = self.table.read();
        let found = table.requests.get(family)?;
        found
            .iter()
            .find(|r| r.0 == weight && r.1 == italic)
            .map(|r| r.2)
    }

    pub fn line_metrics(&self, id: FontId) -> LineMetrics {
        let table = self.table.read();
        let entry = table
            .entries
            .get(usize::from(id.0))
            .or(table.entries.first());
        entry.map_or_else(|| LineMetrics::derived(self.metrics(id)), |e| e.lines)
    }

    pub fn metrics(&self, id: FontId) -> FontMetrics {
        let table = self.table.read();
        let entry = table
            .entries
            .get(usize::from(id.0))
            .or(table.entries.first());
        entry.map_or(
            FontMetrics {
                ascent: 0.0,
                descent: 0.0,
                line_gap: 0.0,
            },
            |e| e.metrics,
        )
    }

    pub fn glyph_bounds(&self, size_q: u16) -> Rect {
        let [left, top, right, bottom] = self.table.read().overhang;
        let size = CGFloat::from(size_q) / 4.0;
        // match rasterize's outward rounding and one pixel for AA.
        // keep the usual two-em allowance for missing or bitmap bounds.
        #[allow(clippy::cast_possible_truncation)] // whole device pixels
        let extent = |em: CGFloat, shift: CGFloat| {
            ((em * size + shift).ceil() + 1.0).max(size * 2.0 + 2.0) as f32
        };
        let x = extent(left, 0.0);
        let y = extent(top, 0.0);
        Rect::new(-x, -y, x + extent(right, 0.75), y + extent(bottom, 0.0))
    }

    /// The font `id` at `size` (pixels). An unknown id gives font 0.
    pub fn sized(&self, id: FontId, size: f32) -> Sized {
        // CoreText reads a size of 0 as "keep the font's own size", which
        // would draw text the caller meant to hide at 16 px
        let size = if size.is_finite() && size > 0.0 {
            size
        } else {
            0.01
        };
        let key = (id.0, size.to_bits());
        if let Some(found) = self.sized.read().get(&key) {
            return found.clone();
        }
        let base = {
            let table = self.table.read();
            let entry = table
                .entries
                .get(usize::from(id.0))
                .or(table.entries.first());
            // an empty table cannot happen after `new`
            entry.map(|e| (e.font.clone(), e.color))
        };
        let (font, color) = base.unwrap_or_else(|| (resolve("system-ui", 400, false), false));
        // SAFETY: a null matrix and no descriptor ask for no change besides
        // the size.
        let copy = unsafe { font.copy_with_attributes(CGFloat::from(size), ptr::null(), None) };
        let made = Sized {
            attrs: attributes(&copy),
            font: copy,
            color,
        };
        {
            let mut sized = self.sized.write();
            if sized.len() >= MAX_SIZED {
                sized.clear();
            }
            sized.insert(key, made.clone());
        }
        // let shaping recognize this font by address
        self.remember(id, &made.font);
        made
    }

    /// The id for the font CoreText used for a run. Fallback fonts
    /// register on first sight.
    pub fn identify(&self, font: &CTFont) -> FontId {
        let address = ptr::from_ref(font) as usize;
        if let Some(seen) = self.seen.try_read()
            && let Some(&(id, _)) = seen.fonts.get(&address)
        {
            return id;
        }
        // SAFETY: `font` is a live CTFont, and a null matrix and no
        // descriptor keep everything but the size.
        let normal = unsafe { font.copy_with_attributes(REF_SIZE, ptr::null(), None) };
        let known = self.table.read().by_font.get(&normal).copied();
        // register checks again under the write lock in case of a race.
        let id = known.unwrap_or_else(|| register(&mut self.table.write(), normal));
        self.remember(id, font);
        id
    }

    // never wait for address churn on another shaping thread. evict
    // one retained font at a time and release it outside the lock.
    fn remember(&self, id: FontId, font: &CTFont) {
        let Some(mut seen) = self.seen.try_write() else {
            return;
        };
        let address = ptr::from_ref(font) as usize;
        if seen.fonts.contains_key(&address) {
            return;
        }
        let retired = if seen.order.len() == MAX_SEEN {
            let oldest = seen.order.pop_front().expect("full address cache");
            seen.fonts.remove(&oldest)
        } else {
            None
        };
        // SAFETY: retain the live CTFont so its address stays unique.
        let kept = unsafe { CFRetained::retain(NonNull::from(font)) };
        seen.order.push_back(address);
        seen.fonts.insert(address, (id, kept));
        drop(seen);
        drop(retired);
    }
}

/// What a registered font is, from CoreText's own reading of it.
fn face(font: CFRetained<CTFont>) -> Face {
    // SAFETY: read-only queries on a live font; the traits dictionary
    // holds a number under the weight key.
    let (family, postscript, traits, symbolic) = unsafe {
        (
            font.family_name().to_string(),
            font.post_script_name().to_string(),
            font.traits(),
            font.symbolic_traits(),
        )
    };
    // SAFETY: CoreText's own constant; the value is a CFNumber when present.
    let weight = unsafe {
        let traits = CFRetained::cast_unchecked::<CFDictionary<CFString, CFNumber>>(traits);
        traits.get(kCTFontWeightTrait)
    }
    .and_then(|n| n.as_f64())
    .map_or(400, css_weight);
    Face {
        family: family.to_lowercase().into(),
        weight,
        italic: symbolic.contains(CTFontSymbolicTraits::ItalicTrait),
        postscript,
        font,
    }
}

/// The font for a request among registered faces, or none when the family
/// has none.
fn registered(
    faces: &[Face],
    family: &str,
    weight: u16,
    italic: bool,
) -> Option<CFRetained<CTFont>> {
    let family = family.to_lowercase();
    let of_family: Vec<&Face> = faces.iter().filter(|f| *f.family == *family).collect();
    let styles: Vec<(u16, bool)> = of_family.iter().map(|f| (f.weight, f.italic)).collect();
    best_match(&styles, weight, italic).map(|at| of_family[at].font.clone())
}

/// The index of the face CSS font matching picks, which is what the old
/// viewer's font-kit did: the slant first (an italic request takes an
/// italic face when there is one, a normal request a normal one), then the
/// weight. A weight of 400 tries 500 before going lighter, and 500 tries
/// 400; a lighter request looks lighter first, a heavier one heavier
/// first. Nothing synthesizes: bold with no bold face is the nearest
/// heavier face, or else the heaviest.
fn best_match(faces: &[(u16, bool)], weight: u16, italic: bool) -> Option<usize> {
    let styled: Vec<usize> = (0..faces.len()).filter(|&i| faces[i].1 == italic).collect();
    let pool = if styled.is_empty() {
        (0..faces.len()).collect()
    } else {
        styled
    };
    let weight = weight.clamp(1, 1000);
    let weight_of = |i: usize| faces[i].0;
    // the nearest face by `key` among those that pass `keep`
    let nearest = |keep: &dyn Fn(u16) -> bool, key: &dyn Fn(u16) -> u16| {
        pool.iter()
            .copied()
            .filter(|&i| keep(weight_of(i)))
            .min_by_key(|&i| key(weight_of(i)))
    };
    let lighter = || nearest(&|w| w < weight, &|w| weight - w);
    let heavier = || nearest(&|w| w > weight, &|w| w - weight);
    if let Some(&exact) = pool.iter().find(|&&i| weight_of(i) == weight) {
        return Some(exact);
    }
    match weight {
        // between 400 and 500: a heavier face up to 500 first
        401..=499 => nearest(&|w| w > weight && w <= 500, &|w| w - weight)
            .or_else(lighter)
            .or_else(heavier),
        // 400 looks at 500 first, as the specification has it
        400 => nearest(&|w| w == 500, &|_| 0)
            .or_else(lighter)
            .or_else(heavier),
        500 => nearest(&|w| w == 400, &|_| 0)
            .or_else(lighter)
            .or_else(heavier),
        ..400 => lighter().or_else(heavier),
        _ => heavier().or_else(lighter),
    }
}

/// The CSS weight nearest a CoreText weight trait: the inverse of
/// [`weight_trait`] at the hundreds.
fn css_weight(trait_value: f64) -> u16 {
    (1..=9u16)
        .map(|h| h * 100)
        .min_by(|&a, &b| {
            let (da, db) = (
                (weight_trait(a) - trait_value).abs(),
                (weight_trait(b) - trait_value).abs(),
            );
            da.total_cmp(&db)
        })
        .unwrap_or(400)
}

/// Adds a font at `REF_SIZE`, or finds it. A full table (65536 fonts)
/// answers font 0.
fn register(table: &mut Table, font: CFRetained<CTFont>) -> FontId {
    if let Some(&id) = table.by_font.get(&font) {
        return id;
    }
    let Ok(index) = u16::try_from(table.entries.len()) else {
        return FontId(0);
    };
    let id = FontId(index);
    // SAFETY: this is a live font at REF_SIZE. CoreText y grows up.
    let bounds = unsafe { font.bounding_box() };
    let x = bounds.origin.x;
    let y = bounds.origin.y;
    let edges = [-x, y + bounds.size.height, x + bounds.size.width, -y];
    for (max, edge) in table.overhang.iter_mut().zip(edges) {
        *max = max.max(edge / REF_SIZE);
    }
    // SAFETY: these read-only metric queries take a live font.
    let (ascent, descent, leading, traits, underline, thickness, x_height) = unsafe {
        (
            font.ascent(),
            font.descent(),
            font.leading(),
            font.symbolic_traits(),
            font.underline_position(),
            font.underline_thickness(),
            font.x_height(),
        )
    };
    #[allow(clippy::cast_possible_truncation)] // metrics are small
    let per_unit = |v: CGFloat| (v / REF_SIZE) as f32;
    let metrics = FontMetrics {
        ascent: per_unit(ascent),
        descent: per_unit(descent),
        line_gap: per_unit(leading),
    };
    // CoreText's underline position is the stroke's center, negative below
    // the baseline; a font without the numbers gets the derived ones
    let thick = per_unit(thickness);
    let lines = if thick > 0.0 {
        LineMetrics {
            underline_position: -per_unit(underline) - thick / 2.0,
            underline_thickness: thick,
            strike_position: if x_height > 0.0 {
                per_unit(x_height) / 2.0
            } else {
                metrics.ascent * 0.3
            },
            strike_thickness: thick,
        }
    } else {
        LineMetrics::derived(metrics)
    };
    table.entries.push(Entry {
        metrics,
        lines,
        color: traits.contains(CTFontSymbolicTraits::ColorGlyphsTrait),
        font: font.clone(),
    });
    table.by_font.insert(font, id);
    id
}

fn attributes(font: &CTFont) -> CFRetained<CFDictionary> {
    // SAFETY: the key is CoreText's own constant and the value a CTFont,
    // which is what the attribute documents.
    let key = unsafe { kCTFontAttributeName };
    CFDictionary::<CFString, CFType>::from_slices(&[key], &[font.as_ref()])
        .as_opaque()
        .retain()
}

/// The CoreText weight trait for a CSS weight: the values `AppKit`'s
/// `NSFontWeight` constants have for the hundreds, in between linearly.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0.0..=8.0 after the clamp
fn weight_trait(weight: u16) -> CGFloat {
    const TABLE: [CGFloat; 9] = [-0.8, -0.6, -0.4, 0.0, 0.23, 0.3, 0.4, 0.56, 0.62];
    let w = CGFloat::from(weight.clamp(100, 900) - 100) / 100.0;
    let low = w.floor();
    let index = low as usize;
    let next = TABLE[(index + 1).min(8)];
    TABLE[index] + (next - TABLE[index]) * (w - low)
}

/// A font for a request, at `REF_SIZE`. Never fails: whatever cannot be
/// resolved becomes the system UI font, and then Helvetica.
fn resolve(family: &str, weight: u16, italic: bool) -> CFRetained<CTFont> {
    match family {
        "system-ui" => system(weight, italic, false),
        "ui-monospace" => system(weight, italic, true),
        _ => named(family, weight, italic).unwrap_or_else(|| system(weight, italic, false)),
    }
}

fn traits_attributes(
    weight: u16,
    italic: bool,
    extra: Option<(&CFString, &CFString)>,
) -> CFRetained<CFDictionary<CFString, CFType>> {
    // SAFETY: CoreText's own constants.
    let (weight_key, symbolic_key) = unsafe { (kCTFontWeightTrait, kCTFontSymbolicTrait) };
    let weight = CFNumber::new_f64(weight_trait(weight));
    let symbolic = CFNumber::new_i32(i32::from(italic));
    let mut keys = vec![weight_key];
    let mut values: Vec<&CFType> = vec![weight.as_ref()];
    if italic {
        keys.push(symbolic_key);
        values.push(symbolic.as_ref());
    }
    if let Some((key, value)) = extra {
        keys.push(key);
        values.push(value.as_ref());
    }
    CFDictionary::<CFString, CFType>::from_slices(&keys, &values)
}

/// The system UI font (or its monospaced design) at a weight and slant.
fn system(weight: u16, italic: bool, mono: bool) -> CFRetained<CTFont> {
    // SAFETY: plain CoreText constructors; a null matrix means identity.
    unsafe {
        let Some(base) = CTFont::new_ui_font_for_language(CTFontUIFontType::System, REF_SIZE, None)
        else {
            return CTFont::with_name(&CFString::from_str("Helvetica"), REF_SIZE, ptr::null());
        };
        let key = CFString::from_str(DESIGN_KEY);
        let design = CFString::from_str(DESIGN_MONO);
        let extra = mono.then_some((&*key, &*design));
        let traits = traits_attributes(weight, italic, extra);
        let attrs = CFDictionary::<CFString, CFType>::from_slices(
            &[kCTFontTraitsAttribute],
            &[traits.as_ref()],
        );
        let descriptor = base
            .font_descriptor()
            .copy_with_attributes(attrs.as_opaque());
        CTFont::with_font_descriptor(&descriptor, REF_SIZE, ptr::null())
    }
}

/// A font from a family name, when CoreText knows the family: it answers
/// an unknown name with a default font, which this detects by name.
fn named(family: &str, weight: u16, italic: bool) -> Option<CFRetained<CTFont>> {
    let name = CFString::from_str(family);
    // SAFETY: CoreText's own constants and plain constructors.
    let font = unsafe {
        let mut keys = vec![kCTFontFamilyNameAttribute];
        let traits = traits_attributes(weight, italic, None);
        let mut values: Vec<&CFType> = vec![name.as_ref()];
        if weight != 400 || italic {
            keys.push(kCTFontTraitsAttribute);
            values.push(traits.as_ref());
        }
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
        let descriptor = CTFontDescriptor::with_attributes(attrs.as_opaque());
        CTFont::with_font_descriptor(&descriptor, REF_SIZE, ptr::null())
    };
    // SAFETY: read-only name queries on a live font.
    let (found_family, found_name) = unsafe { (font.family_name(), font.post_script_name()) };
    let wanted = family.to_lowercase();
    let known = found_family.to_string().to_lowercase() == wanted
        || found_name.to_string().to_lowercase() == wanted;
    known.then_some(font)
}

#[cfg(test)]
mod tests {
    use super::{best_match, css_weight, weight_trait};
    use crate::text::{CoreTextShaper, FontId};

    #[test]
    fn a_known_run_font_does_not_require_an_exclusive_font_table() {
        use std::{sync::mpsc, thread, time::Duration};

        let shaper = CoreTextShaper::new();
        let (send, done) = mpsc::channel();
        let identified = thread::scope(|scope| {
            // the face is registered, but the address cache is busy.
            let held = shaper.fonts.table.read();
            let busy = shaper.fonts.seen.write();
            let shaper = &shaper;
            scope.spawn(move || {
                let font = shaper.fonts.table.read().entries[0].font.clone();
                send.send(shaper.fonts.identify(&font)).unwrap();
            });
            let result = done.recv_timeout(Duration::from_secs(5));
            drop(busy);
            drop(held);
            result
        });
        assert_eq!(identified, Ok(FontId(0)));
    }

    #[test]
    fn address_churn_retires_one_font_without_changing_its_id() {
        let fonts = super::Fonts::new();
        let first = fonts.sized(FontId(0), 17.0);
        let address = std::ptr::from_ref(&*first.font) as usize;
        for n in 1..=u16::try_from(super::MAX_SEEN).unwrap() {
            fonts.sized(FontId(0), 17.0 + f32::from(n));
        }
        {
            let seen = fonts.seen.read();
            assert_eq!(seen.order.len(), super::MAX_SEEN);
            assert_eq!(seen.fonts.len(), super::MAX_SEEN);
            assert!(!seen.fonts.contains_key(&address));
        }
        assert_eq!(fonts.identify(&first.font), FontId(0));
        assert!(fonts.seen.read().fonts.contains_key(&address));
    }

    #[test]
    fn weights_round_trip_through_the_trait() {
        for w in (1..=9).map(|h| h * 100) {
            assert_eq!(css_weight(weight_trait(w)), w);
        }
    }

    // the faces of IBM Plex Sans: regular, medium, semibold, italic
    const SANS: [(u16, bool); 4] = [(400, false), (500, false), (600, false), (400, true)];
    // IBM Plex Mono: regular, medium
    const MONO: [(u16, bool); 2] = [(400, false), (500, false)];

    #[test]
    fn matching_follows_css_like_the_old_viewer() {
        let pick = |faces: &[(u16, bool)], w, i| best_match(faces, w, i).map(|at| faces[at]);
        // what exists
        assert_eq!(pick(&SANS, 400, false), Some((400, false)));
        assert_eq!(pick(&SANS, 500, false), Some((500, false)));
        assert_eq!(pick(&SANS, 600, false), Some((600, false)));
        assert_eq!(pick(&SANS, 400, true), Some((400, true)));
        // missing weights: bold takes the heaviest, light the lightest,
        // and a heavier request on an italic request still finds italic
        assert_eq!(pick(&SANS, 700, false), Some((600, false)));
        assert_eq!(pick(&SANS, 900, false), Some((600, false)));
        assert_eq!(pick(&SANS, 300, false), Some((400, false)));
        assert_eq!(pick(&SANS, 100, false), Some((400, false)));
        assert_eq!(pick(&SANS, 700, true), Some((400, true)));
        assert_eq!(pick(&SANS, 600, true), Some((400, true)));
        // mono has no italic and no semibold or bold
        assert_eq!(pick(&MONO, 400, true), Some((400, false)));
        assert_eq!(pick(&MONO, 600, false), Some((500, false)));
        assert_eq!(pick(&MONO, 700, false), Some((500, false)));
        assert_eq!(pick(&MONO, 300, false), Some((400, false)));
        assert_eq!(best_match(&[], 400, false), None);
    }
    #[test]
    fn weights_map_like_appkit() {
        assert!((weight_trait(400) - 0.0).abs() < 1e-9);
        assert!((weight_trait(700) - 0.4).abs() < 1e-9);
        assert!((weight_trait(450) - 0.115).abs() < 1e-9);
        assert!((weight_trait(0) - -0.8).abs() < 1e-9);
        assert!((weight_trait(2000) - 0.62).abs() < 1e-9);
    }
}
