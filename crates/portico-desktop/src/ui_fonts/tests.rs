//! Headless checks for the interface font weights.
//!
//! Every measurement goes through a real `egui::Context` and the real
//! `epaint` glyph atlas: glyph ink is counted from atlas pixels, not inferred
//! from font metadata.

use super::*;
use eframe::egui::{Color32, Context, FontId, Pos2, RawInput, Rect, TextStyle, vec2};

const SIZE: f32 = 14.0;

/// Junk buffer used to prove the "font missing / unreadable" path.
static JUNK: [u8; 64] = [0u8; 64];

fn context() -> Context {
    let ctx = Context::default();
    frame(&ctx);
    ctx
}

/// One headless frame, which is what installs queued `set_fonts` definitions.
fn frame(ctx: &Context) {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
        ..Default::default()
    };
    let _ = ctx.run_ui(input, |_| {});
}

/// Install `weight` and run a frame, so the atlas is built from the new face.
fn select(ctx: &Context, weight: UiFontWeight) {
    apply(ctx, weight);
    frame(ctx);
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Measured {
    /// Sum of glyph advances in points.
    advance: f32,
    /// Opaque pixels in the atlas for all glyphs of the string.
    ink: u32,
    /// Tallest glyph bitmap, in texels.
    ink_height: u32,
    /// Row ascent and row height reported by the shaped glyphs.
    ascent: f32,
    row_height: f32,
    glyphs: usize,
    /// Order-sensitive hash of the glyph atlas rectangles and advances.
    signature: u64,
}

fn measure(ctx: &Context, text: &str, family: FontFamily) -> Measured {
    measure_at(ctx, text, family, SIZE)
}

fn measure_at(ctx: &Context, text: &str, family: FontFamily, size: f32) -> Measured {
    ctx.fonts_mut(|fonts| {
        let id = FontId::new(size, family);
        let galley = fonts.layout_no_wrap(text.to_owned(), id, Color32::WHITE);
        let image = fonts.image();
        let mut out = Measured {
            advance: 0.0,
            ink: 0,
            ink_height: 0,
            ascent: 0.0,
            row_height: 0.0,
            glyphs: 0,
            signature: 0xcbf2_9ce4_8422_2325,
        };
        let mut hash = out.signature;
        for placed in &galley.rows {
            for glyph in &placed.row.glyphs {
                out.glyphs += 1;
                out.advance += glyph.advance_width;
                out.ascent = out.ascent.max(glyph.font_ascent);
                out.row_height = out.row_height.max(glyph.font_height);
                hash = fnv(hash, u64::from(glyph.chr as u32));
                hash = fnv(hash, glyph.advance_width.to_bits() as u64);
                let uv = glyph.uv_rect;
                let h = usize::from(uv.max[1].saturating_sub(uv.min[1]));
                hash = fnv(hash, u64::from(uv.min[0]) << 32 | u64::from(uv.min[1]));
                hash = fnv(hash, u64::from(uv.max[0]) << 32 | u64::from(uv.max[1]));
                out.ink_height = out.ink_height.max(h as u32);
                for y in usize::from(uv.min[1])..usize::from(uv.max[1]) {
                    for x in usize::from(uv.min[0])..usize::from(uv.max[0]) {
                        if x >= image.size[0] || y >= image.size[1] {
                            continue;
                        }
                        if image.pixels[y * image.size[0] + x].a() > 16 {
                            out.ink += 1;
                        }
                    }
                }
            }
        }
        out.signature = hash;
        out
    })
}

fn fnv(mut hash: u64, value: u64) -> u64 {
    for byte in value.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[test]
fn weights_are_real_distinct_glyphs_at_one_size() {
    let ctx = context();
    let text = "Порт Port 0123";
    let mut seen = Vec::new();
    for weight in [
        UiFontWeight::Light,
        UiFontWeight::Regular,
        UiFontWeight::Bold,
    ] {
        select(&ctx, weight);
        let measured = measure(&ctx, text, FontFamily::Proportional);
        println!("{weight:?}: {measured:?}");
        assert!(
            measured.glyphs >= text.chars().count(),
            "{weight:?}: glyphs dropped"
        );
        assert!(measured.ink > 0, "{weight:?}: nothing rasterized");
        seen.push((weight, measured));
    }
    let light = seen[0].1;
    let regular = seen[1].1;
    let bold = seen[2].1;

    // Same size and same line metrics: only the stems may change.
    assert_eq!(light.ascent, regular.ascent, "ascent changed with weight");
    assert_eq!(regular.ascent, bold.ascent, "ascent changed with weight");
    assert_eq!(
        light.row_height, regular.row_height,
        "row height changed with weight"
    );
    assert_eq!(
        regular.row_height, bold.row_height,
        "row height changed with weight"
    );

    // Real outlines: ink grows monotonically light -> regular -> bold.
    assert!(
        light.ink < regular.ink,
        "light ink {} not below regular {}",
        light.ink,
        regular.ink
    );
    assert!(
        regular.ink < bold.ink,
        "regular ink {} not below bold {}",
        regular.ink,
        bold.ink
    );
    // And the atlas content really differs, not only its amount.
    assert_ne!(light.signature, regular.signature);
    assert_ne!(regular.signature, bold.signature);
    assert_ne!(light.signature, bold.signature);
    // Bold is also physically wider, as a bold face should be.
    assert!(bold.advance > light.advance, "bold advance not wider");
}

#[test]
fn weights_stay_distinct_at_the_default_body_size() {
    // The GUI keeps `epaint`'s own `TextStyle` sizes, so the weight has to be
    // visible at whatever size the interface actually draws at.
    let ctx = context();
    let size = ctx.style_of(ctx.theme()).text_styles[&TextStyle::Body].size;
    assert!(size > 0.0);
    let mut measured = Vec::new();
    for weight in [
        UiFontWeight::Light,
        UiFontWeight::Regular,
        UiFontWeight::Bold,
    ] {
        select(&ctx, weight);
        let body = measure_at(
            &ctx,
            "Толщина шрифта / Font weight",
            FontFamily::Proportional,
            size,
        );
        println!("body {size}pt {weight:?}: {body:?}");
        measured.push(body);
    }
    assert!(
        measured[0].ink < measured[1].ink && measured[1].ink < measured[2].ink,
        "weights collapse at the body size {size}: {:?}",
        measured.iter().map(|m| m.ink).collect::<Vec<_>>()
    );
    assert!(
        measured[0].signature != measured[1].signature
            && measured[1].signature != measured[2].signature,
        "atlas bitmaps are identical at the body size {size}"
    );
    assert_eq!(measured[0].row_height, measured[2].row_height);
}

#[test]
fn cyrillic_glyphs_are_drawn_by_the_interface_face() {
    // Cyrillic must come from Cantarell itself, not from a fallback: the ink of a
    // Cyrillic-only string has to grow with the weight exactly like Latin does.
    let ctx = context();
    let text = "Порт Ёжик";
    let mut inks = Vec::new();
    for weight in [
        UiFontWeight::Light,
        UiFontWeight::Regular,
        UiFontWeight::Bold,
    ] {
        select(&ctx, weight);
        let measured = measure(&ctx, text, FontFamily::Proportional);
        println!("cyrillic {weight:?}: {measured:?}");
        println!("{}", glyph_art(&ctx, 'П'));
        inks.push(measured.ink);
    }
    assert!(
        inks[0] < inks[1],
        "light Cyrillic ink {} not below regular {}",
        inks[0],
        inks[1]
    );
    assert!(
        inks[1] < inks[2],
        "regular Cyrillic ink {} not below bold {}",
        inks[1],
        inks[2]
    );
}

/// ASCII picture of one glyph bitmap from the atlas, for eyeballing the weight.
fn glyph_art(ctx: &Context, chr: char) -> String {
    ctx.fonts_mut(|fonts| {
        let id = FontId::new(SIZE, FontFamily::Proportional);
        let galley = fonts.layout_no_wrap(chr.to_string(), id, Color32::WHITE);
        let image = fonts.image();
        let Some(glyph) = galley.rows.first().and_then(|row| row.row.glyphs.first()) else {
            return format!("{chr}: no glyph\n");
        };
        let uv = glyph.uv_rect;
        let mut out = format!(
            "{chr} {}x{} texels\n",
            uv.max[0] - uv.min[0],
            uv.max[1] - uv.min[1]
        );
        for y in usize::from(uv.min[1])..usize::from(uv.max[1]) {
            let mut line = String::from("  |");
            for x in usize::from(uv.min[0])..usize::from(uv.max[0]) {
                let alpha = image.pixels[y * image.size[0] + x].a();
                line.push(match alpha {
                    160..=255 => '#',
                    48..=159 => '+',
                    1..=47 => '.',
                    _ => ' ',
                });
            }
            line.push('|');
            out.push_str(&line);
            out.push('\n');
        }
        out
    })
}

#[test]
fn cyrillic_and_latin_are_covered_by_the_face() {
    let ctx = context();
    for weight in [
        UiFontWeight::Light,
        UiFontWeight::Regular,
        UiFontWeight::Bold,
    ] {
        select(&ctx, weight);
        let face = face_name(weight);
        let covered = ctx.fonts_mut(|f| {
            let definitions = f.definitions();
            assert_eq!(
                definitions.families[&FontFamily::Proportional]
                    .first()
                    .map(String::as_str),
                Some(face),
                "{weight:?}: proportional family is not the interface face"
            );
            f.has_glyphs(
                &FontId::new(SIZE, FontFamily::Proportional),
                "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ абвгдеёжзийклмнопрстуфхцчшщъыьэюя №«»—–…",
            )
        });
        assert!(covered, "{weight:?}: Cyrillic coverage missing");
    }
}

#[test]
fn switching_back_and_forth_keeps_text_intact() {
    let ctx = context();
    let text = "Толщина шрифта / Font weight";
    select(&ctx, UiFontWeight::Regular);
    let start = measure(&ctx, text, FontFamily::Proportional);
    select(&ctx, UiFontWeight::Bold);
    let bold = measure(&ctx, text, FontFamily::Proportional);
    select(&ctx, UiFontWeight::Light);
    let light = measure(&ctx, text, FontFamily::Proportional);
    select(&ctx, UiFontWeight::Regular);
    let back = measure(&ctx, text, FontFamily::Proportional);

    assert_eq!(
        start, back,
        "returning to Regular did not restore the same text"
    );
    assert_ne!(start, bold);
    assert_ne!(start, light);
    assert!(bold.ink > start.ink && start.ink > light.ink);
}

#[test]
fn repeating_the_active_weight_does_not_rebuild_fonts() {
    let ctx = context();
    select(&ctx, UiFontWeight::Regular);
    let before = measure(&ctx, "Порт", FontFamily::Proportional);
    let start = rebuilds();

    for _ in 0..5 {
        select(&ctx, UiFontWeight::Regular);
    }
    assert_eq!(rebuilds(), start, "same weight rebuilt the font atlas");
    assert_eq!(measure(&ctx, "Порт", FontFamily::Proportional), before);

    select(&ctx, UiFontWeight::Bold);
    assert!(rebuilds() > start, "new weight did not rebuild");
}

#[test]
fn missing_glyphs_fall_back_in_every_weight() {
    let ctx = context();
    // Not in Cantarell: emoji, CJK, a few technical symbols.
    let text = "🙂漢⌘✓";
    for weight in [UiFontWeight::Light, UiFontWeight::Bold] {
        select(&ctx, weight);
        let measured = measure(&ctx, text, FontFamily::Proportional);
        println!("fallback {weight:?}: {measured:?}");
        assert!(measured.ink > 0, "{weight:?}: fallback produced no ink");
        assert_eq!(
            measured.glyphs,
            text.chars().count(),
            "{weight:?}: glyphs dropped"
        );
    }
}

#[test]
fn terminal_family_and_palette_are_untouched() {
    let default = FontDefinitions::default();
    let ours = definitions(UiFontWeight::Bold);
    assert_eq!(
        ours.families[&FontFamily::Monospace],
        default.families[&FontFamily::Monospace],
        "terminal font family changed"
    );
    let ctx = context();
    let reference = measure(&ctx, "ssh 10.0.0.1", FontFamily::Monospace);
    select(&ctx, UiFontWeight::Bold);
    let after = measure(&ctx, "ssh 10.0.0.1", FontFamily::Monospace);
    assert_eq!(reference, after, "terminal text changed with the UI weight");

    // Interface text styles (sizes) are never rewritten by this module.
    assert_eq!(
        ctx.style_of(ctx.theme()).text_styles,
        egui::Style::default().text_styles,
        "text styles were modified"
    );
}

#[test]
fn unreadable_font_degrades_to_the_defaults() {
    let fallback = definitions_from(UiFontWeight::Bold, &JUNK);
    assert!(
        !fallback.font_data.contains_key(FACE_BOLD),
        "junk buffer was installed as a font"
    );
    assert_eq!(
        fallback.families[&FontFamily::Proportional],
        FontDefinitions::default().families[&FontFamily::Proportional],
        "degraded definitions do not match the defaults"
    );

    // A truncated real file is rejected too, and applying it must not panic.
    let truncated: &'static [u8] = &CANTARELL[..40];
    assert!(!valid_face(truncated));
    let ctx = context();
    let junk_definitions = definitions_from(UiFontWeight::Bold, &JUNK);
    ctx.set_fonts(junk_definitions);
    frame(&ctx);
    assert!(measure(&ctx, "Порт", FontFamily::Proportional).ink > 0);
}

#[test]
fn shipped_face_is_a_variable_cantarell() {
    assert!(
        valid_face(CANTARELL),
        "embedded file is not a readable sfnt"
    );
    let tags = table_directory(CANTARELL).expect("table directory");
    for needed in [b"fvar", b"cmap", b"head", b"hhea", b"maxp", b"hmtx"] {
        assert!(tags.iter().any(|tag| tag == needed), "missing {:?}", needed);
    }
    assert_eq!(
        u16::from_be_bytes([CANTARELL[4], CANTARELL[5]]),
        u16::try_from(tags.len()).expect("table count fits")
    );
}
