//! Interface font weights: light, regular and bold at one size.
//!
//! The interface face is Cantarell (variable font, `wght` 100..800), shipped
//! unmodified in `assets/fonts/Cantarell-VF.otf` and embedded at build time.
//! Cantarell 0.311 is licensed under the SIL Open Font License 1.1 — see
//! `assets/fonts/LICENSE-OFL-1.1.txt` and `assets/fonts/SOURCE.md`.
//!
//! Only the *proportional* interface family is switched: the weight is applied
//! as a real variation instance of the same file at the same size, so glyph
//! outlines (stem weight) differ while line metrics, size and colours do not.
//! The terminal family ([`FontFamily::Monospace`]) and its palette are left
//! exactly as `epaint` defines them.

use eframe::egui;
use eframe::egui::epaint::text::VariationCoords;
use eframe::egui::{FontData, FontDefinitions, FontFamily, FontTweak, Id};
use portico_model::UiFontWeight;
use std::sync::Arc;

/// Cantarell 0.311, variable, `wght` 100..800, 1223 glyphs (Latin + Cyrillic).
const CANTARELL: &[u8] = include_bytes!("../assets/fonts/Cantarell-VF.otf");

const FACE_LIGHT: &str = "portico-ui-light-300";
const FACE_REGULAR: &str = "portico-ui-regular-400";
const FACE_BOLD: &str = "portico-ui-bold-700";

/// Fallback after the interface face, in priority order.
/// `Ubuntu-Light`, emoji fonts and `Hack` come from `epaint`'s `default_fonts`,
/// so a glyph missing from Cantarell still resolves instead of showing a box.
const FALLBACKS: [&str; 4] = [
    "Ubuntu-Light",
    "NotoEmoji-Regular",
    "emoji-icon-font",
    "Hack",
];

// Number of `set_fonts` calls this module issued. Tests use the delta to prove
// that re-selecting the active weight does not rebuild the atlas.
//
// Per-thread: `cargo test` runs every test on its own thread, so a shared
// atomic let unrelated font tests inflate another test's delta.
#[cfg(test)]
std::thread_local! {
    static REBUILDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn note_rebuild() {
    #[cfg(test)]
    REBUILDS.with(|n| n.set(n.get() + 1));
}

/// Rebuilds observed on the calling thread (tests only).
#[cfg(test)]
pub(super) fn rebuilds() -> u32 {
    REBUILDS.with(std::cell::Cell::get)
}

/// `wght` value of the shipped instance for each selectable weight.
const fn wght(weight: UiFontWeight) -> f32 {
    match weight {
        UiFontWeight::Light => 300.0,
        UiFontWeight::Regular => 400.0,
        UiFontWeight::Bold => 700.0,
    }
}

/// Key of the interface face in [`FontDefinitions::font_data`].
const fn face_name(weight: UiFontWeight) -> &'static str {
    match weight {
        UiFontWeight::Light => FACE_LIGHT,
        UiFontWeight::Regular => FACE_REGULAR,
        UiFontWeight::Bold => FACE_BOLD,
    }
}

/// Apply `weight` to the interface family, rebuilding fonts only on change.
///
/// Safe to call every frame: the requested weight is remembered in the egui
/// context, and a repeat call of the active weight returns without touching the
/// font atlas. Called from `app::appearance` before layout.
pub(crate) fn apply(ctx: &egui::Context, weight: UiFontWeight) {
    let key = Id::new("portico-ui-font-weight");
    if ctx.data(|d| d.get_temp::<UiFontWeight>(key)) == Some(weight) {
        return;
    }
    let definitions = definitions(weight);
    // An unreadable face degrades to `epaint`'s defaults instead of panicking;
    // font ids and sizes stay valid, only the weight is not applied.
    if definitions.font_data.contains_key(face_name(weight)) {
        ctx.set_fonts(definitions);
        note_rebuild();
        // `epaint` installs queued definitions at the end of a pass, so ask for
        // one more frame instead of leaving the old weight on screen when the
        // user switches and then goes idle.
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(key, weight));
}

/// Font definitions for `weight`, built from the embedded Cantarell file.
fn definitions(weight: UiFontWeight) -> FontDefinitions {
    definitions_from(weight, CANTARELL)
}

/// Same as [`definitions`], but over arbitrary file bytes.
///
/// `bytes` must be `'static` because `FontData::from_static` borrows it; tests
/// pass truncated or junk buffers to prove the absence handling below.
fn definitions_from(weight: UiFontWeight, bytes: &'static [u8]) -> FontDefinitions {
    let mut definitions = FontDefinitions::default();
    if !valid_face(bytes) {
        return definitions;
    }
    let face = face_name(weight);
    definitions.font_data.insert(
        face.to_owned(),
        Arc::new(FontData::from_static(bytes).tweak(FontTweak {
            coords: VariationCoords::new([(b"wght", wght(weight))]),
            ..Default::default()
        })),
    );
    let mut chain = Vec::with_capacity(1 + FALLBACKS.len());
    chain.push(face.to_owned());
    chain.extend(FALLBACKS.iter().map(|name| (*name).to_owned()));
    definitions.families.insert(FontFamily::Proportional, chain);
    definitions
}

/// Minimal sfnt sanity check: magic, table directory bounds and a `cmap` table.
///
/// Kept dependency-free on purpose — the module owns no font parser, it only
/// needs to detect a missing or truncated asset before handing it to `epaint`.
fn valid_face(bytes: &[u8]) -> bool {
    let Some(tables) = table_directory(bytes) else {
        return false;
    };
    tables.iter().any(|tag| tag == b"cmap")
}

/// Table tags of the first sfnt face, if the file is a well-formed OTF/TTF.
fn table_directory(bytes: &[u8]) -> Option<Vec<[u8; 4]>> {
    let header = bytes.get(..12)?;
    let magic: [u8; 4] = header.get(..4)?.try_into().ok()?;
    let accepted = [b"OTTO".as_slice(), b"true", b"ttcf", &[0, 1, 0, 0]]
        .iter()
        .any(|known| *known == magic);
    if !accepted {
        return None;
    }
    let count = usize::from(u16::from_be_bytes(header.get(4..6)?.try_into().ok()?));
    if count == 0 {
        return None;
    }
    let mut tags = Vec::with_capacity(count);
    for index in 0..count {
        let record = 12 + index * 16;
        let tag: [u8; 4] = bytes.get(record..record + 4)?.try_into().ok()?;
        tags.push(tag);
    }
    Some(tags)
}

#[cfg(test)]
mod tests;
