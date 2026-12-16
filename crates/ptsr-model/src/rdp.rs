//! Graphical sessions have a separate input type and a one-slot, non-serializable screen.
pub mod clipboard;
pub mod file;
pub mod metrics;
pub mod rdpdr;
pub mod reconnect;
use std::sync::{Arc, Mutex};
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Options {
    pub strict_name: bool,
    pub wallpaper: bool,
    pub dragging: bool,
    pub animations: bool,
    pub styles: bool,
    pub smoothing: bool,
    pub composition: bool,
    pub depth: Depth,
    /// Текстовый канал буфера обмена: по умолчанию выключен в обе стороны.
    pub clipboard: clipboard::Policy,
}
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Depth {
    #[default]
    Auto,
    Bpp16,
    Bpp24,
    Bpp32,
}
impl Options {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}
impl Default for Options {
    fn default() -> Self {
        Self {
            strict_name: false,
            wallpaper: true,
            dragging: false,
            animations: false,
            styles: true,
            smoothing: true,
            composition: false,
            depth: Depth::Auto,
            clipboard: clipboard::Policy::default(),
        }
    }
}

#[derive(
    Default, Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Resolution {
    #[default]
    #[serde(rename = "1024x768")]
    Standard,
    #[serde(rename = "1280x720")]
    Hd,
    #[serde(rename = "1280x1024")]
    Sxga,
    #[serde(rename = "1600x900")]
    HdPlus,
    #[serde(rename = "1920x1080")]
    FullHd,
}
impl Resolution {
    pub const ALL: [Self; 5] = [
        Self::Standard,
        Self::Hd,
        Self::Sxga,
        Self::HdPlus,
        Self::FullHd,
    ];
    pub fn size(self) -> (u16, u16) {
        match self {
            Self::Standard => (1024, 768),
            Self::Hd => (1280, 720),
            Self::Sxga => (1280, 1024),
            Self::HdPlus => (1600, 900),
            Self::FullHd => (1920, 1080),
        }
    }
    pub fn label(self) -> String {
        let (w, h) = self.size();
        format!("{w} × {h}")
    }
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Key {
        code: u8,
        extended: bool,
        down: bool,
    },
    Unicode {
        unit: u16,
        down: bool,
    },
    Move {
        x: u16,
        y: u16,
    },
    Button {
        which: Button,
        down: bool,
        x: u16,
        y: u16,
    },
    Wheel {
        horizontal: bool,
        delta: i16,
        x: u16,
        y: u16,
    },
}
/// A full frame is never queued behind previous full frames. One immutable copy per update.
#[derive(Default, Clone)]
pub struct Screen(Arc<Mutex<Option<Frame>>>);
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub rgba: Box<[u8]>,
}
impl Frame {
    pub fn valid_size(w: u16, h: u16) -> bool {
        (1..=2048).contains(&w) && (1..=1536).contains(&h)
    }
}
impl Screen {
    pub fn update(&self, w: u16, h: u16, rgba: &[u8]) -> bool {
        if !Frame::valid_size(w, h) || rgba.len() != usize::from(w) * usize::from(h) * 4 {
            return false;
        }
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(Frame {
                width: w,
                height: h,
                rgba: rgba.into(),
            });
            true
        } else {
            false
        }
    }
    pub fn take(&self) -> Option<Frame> {
        self.0.lock().ok()?.take()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_latest_complete_frame_is_retained_and_no_debug_leak() {
        let s = Screen::default();
        assert!(!s.update(2049, 8, &[]));
        assert!(!s.update(1, 1, &[1; 3]));
        assert!(s.update(1, 1, &[1; 4]));
        assert!(s.clone().update(1, 1, &[9; 4]));
        assert_eq!(&*s.take().unwrap().rgba, &[9; 4]);
        assert!(s.take().is_none());
        let e = crate::Event::RdpScreen { pane: 1, screen: s };
        assert_eq!(format!("{e:?}"), "RdpScreen");
        let c = crate::Command::RdpInput {
            pane: 1,
            events: vec![Input::Unicode {
                unit: 88,
                down: true,
            }],
        };
        assert_eq!(format!("{c:?}"), "RdpInput");
    }
}
