//! Per-session terminal appearance (plan item 6.1, lane B).
//!
//! A session may deviate from the global appearance — font size, cursor shape,
//! cursor blink, theme and copy-on-select — and the deviation is stored apart
//! from the base, so it can be dropped without touching the saved settings.
//! This crate does not depend on `portico-model`: `Theme` is mirrored here and
//! the caller maps it to the application theme at the boundary.
use std::fmt;

/// Fixed set of font sizes offered by the interface. A value outside it is a
/// refusal, never a clamp: a silently changed size looks like a rendering bug.
pub const FONT_SIZES: [u8; 6] = [12, 14, 16, 18, 20, 24];

/// Cursor shape for a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorShape {
    #[default]
    Block,
    Beam,
    Underline,
}

/// Whether the cursor blinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorBlink {
    #[default]
    On,
    Off,
}

/// Mirror of the application theme; the caller translates it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    #[default]
    Light,
    Dark,
    BlackGreen,
}

/// A fully specified appearance for one or all sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Appearance {
    pub font_size: u8,
    pub cursor: CursorShape,
    pub blink: CursorBlink,
    pub theme: Theme,
    pub copy_on_select: bool,
}

impl Default for Appearance {
    /// A valid default: the derived one would carry size 0, which no interface
    /// offers, and every caller would have to repair it before use.
    fn default() -> Self {
        Self {
            font_size: 14,
            cursor: CursorShape::Block,
            blink: CursorBlink::On,
            theme: Theme::Light,
            copy_on_select: true,
        }
    }
}

/// Why a per-session appearance was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleError {
    FontSize,
    Colour,
}

impl fmt::Display for StyleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FontSize => "font size is not offered by the interface",
            Self::Colour => "colour is not a twenty-four bit RGB value",
        })
    }
}

impl std::error::Error for StyleError {}

/// A partial appearance: `None` keeps the base value, `Some` overrides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PartialAppearance {
    pub font_size: Option<u8>,
    pub cursor: Option<CursorShape>,
    pub blink: Option<CursorBlink>,
    pub theme: Option<Theme>,
    pub copy_on_select: Option<bool>,
}

impl PartialAppearance {
    /// Field-wise merge over `base`.
    pub fn apply(self, base: Appearance) -> Appearance {
        Appearance {
            font_size: self.font_size.unwrap_or(base.font_size),
            cursor: self.cursor.unwrap_or(base.cursor),
            blink: self.blink.unwrap_or(base.blink),
            theme: self.theme.unwrap_or(base.theme),
            copy_on_select: self.copy_on_select.unwrap_or(base.copy_on_select),
        }
    }
}

/// One session's appearance: a base plus the overrides this session actually set.
#[derive(Debug, Clone)]
pub struct SessionStyle {
    base: Appearance,
    overrides: Option<PartialAppearance>,
}

impl SessionStyle {
    pub fn new(base: Appearance) -> Self {
        Self {
            base,
            overrides: None,
        }
    }

    /// Every appearance handed to the renderer must pass this.
    pub fn validate(appearance: &Appearance) -> Result<(), StyleError> {
        if FONT_SIZES.contains(&appearance.font_size) {
            Ok(())
        } else {
            Err(StyleError::FontSize)
        }
    }

    /// Session-only font size. A refused size leaves the session as it was.
    pub fn set_font_size(&mut self, size: u8) -> Result<(), StyleError> {
        if !FONT_SIZES.contains(&size) {
            return Err(StyleError::FontSize);
        }
        self.overrides
            .get_or_insert_with(PartialAppearance::default)
            .font_size = Some(size);
        Ok(())
    }

    pub fn set_cursor(&mut self, shape: CursorShape) {
        self.overrides
            .get_or_insert_with(PartialAppearance::default)
            .cursor = Some(shape);
    }

    pub fn set_blink(&mut self, blink: CursorBlink) {
        self.overrides
            .get_or_insert_with(PartialAppearance::default)
            .blink = Some(blink);
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.overrides
            .get_or_insert_with(PartialAppearance::default)
            .theme = Some(theme);
    }

    pub fn set_copy_on_select(&mut self, value: bool) {
        self.overrides
            .get_or_insert_with(PartialAppearance::default)
            .copy_on_select = Some(value);
    }

    /// The effective appearance for rendering.
    pub fn resolved(&self) -> Appearance {
        match self.overrides {
            None => self.base,
            Some(partial) => partial.apply(self.base),
        }
    }

    /// Drops every override; `resolved()` equals the base again.
    pub fn reset(&mut self) {
        self.overrides = None;
    }

    pub fn has_overrides(&self) -> bool {
        self.overrides.is_some()
    }
}

/// True only for a value that fits `0xRRGGBB`; a wider value is refused rather
/// than truncated into a different colour.
pub fn colour_ok(value: u32) -> bool {
    value <= 0x00FF_FFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_appearance_is_valid() {
        assert_eq!(Appearance::default().font_size, 14);
        assert_eq!(SessionStyle::validate(&Appearance::default()), Ok(()));
    }

    #[test]
    fn offered_font_sizes_pass() {
        for size in FONT_SIZES {
            let appearance = Appearance {
                font_size: size,
                ..Appearance::default()
            };
            assert_eq!(SessionStyle::validate(&appearance), Ok(()));
        }
        for bad in [0u8, 13, 25, u8::MAX] {
            let appearance = Appearance {
                font_size: bad,
                ..Appearance::default()
            };
            assert_eq!(
                SessionStyle::validate(&appearance),
                Err(StyleError::FontSize)
            );
        }
        let mut style = SessionStyle::new(Appearance::default());
        assert_eq!(style.set_font_size(13), Err(StyleError::FontSize));
        assert_eq!(style.resolved().font_size, 14);
        assert!(!style.has_overrides());
    }

    #[test]
    fn override_changes_only_that_session() {
        let base = Appearance::default();
        let mut left = SessionStyle::new(base);
        let right = SessionStyle::new(base);
        left.set_font_size(20).expect("offered size");
        assert_eq!(left.resolved().font_size, 20);
        assert_eq!(right.resolved().font_size, base.font_size);
        assert!(!right.has_overrides());
    }

    #[test]
    fn reset_restores_base() {
        let base = Appearance::default();
        let mut style = SessionStyle::new(base);
        style.set_font_size(24).expect("offered size");
        style.set_cursor(CursorShape::Beam);
        style.set_blink(CursorBlink::Off);
        assert!(style.has_overrides());
        style.reset();
        assert!(!style.has_overrides());
        assert_eq!(style.resolved(), base);
    }

    #[test]
    fn unset_override_keeps_base() {
        let base = Appearance {
            font_size: 18,
            cursor: CursorShape::Block,
            blink: CursorBlink::On,
            theme: Theme::Light,
            copy_on_select: true,
        };
        let mut style = SessionStyle::new(base);
        style.set_theme(Theme::Dark);
        let resolved = style.resolved();
        assert_eq!(resolved.theme, Theme::Dark);
        assert_eq!(resolved.font_size, 18);
        assert_eq!(resolved.cursor, CursorShape::Block);
        assert_eq!(resolved.blink, CursorBlink::On);
        assert!(resolved.copy_on_select);
    }

    #[test]
    fn colour_bounds() {
        assert!(colour_ok(0));
        assert!(colour_ok(0x00FF_FFFF));
        assert!(!colour_ok(0x0100_0000));
        assert!(!colour_ok(u32::MAX));
    }

    #[test]
    fn partial_apply_is_field_wise() {
        let base = Appearance::default();
        let partial = PartialAppearance {
            cursor: Some(CursorShape::Underline),
            ..PartialAppearance::default()
        };
        let result = partial.apply(base);
        assert_eq!(result.cursor, CursorShape::Underline);
        assert_eq!(result.font_size, base.font_size);
        assert_eq!(result.blink, base.blink);
        assert_eq!(result.theme, base.theme);
        assert_eq!(result.copy_on_select, base.copy_on_select);
    }

    #[test]
    fn error_messages_are_distinct() {
        let size = StyleError::FontSize.to_string();
        let colour = StyleError::Colour.to_string();
        assert_ne!(size, colour);
        assert!(!size.chars().any(|c| c.is_ascii_digit()));
        assert!(!colour.chars().any(|c| c.is_ascii_digit()));
    }
}
