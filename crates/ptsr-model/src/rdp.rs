//! Graphical sessions have a separate input type and a one-slot, non-serializable screen.
pub mod clipboard;
pub mod file;
pub mod metrics;
pub mod rdpdr;
pub mod reconnect;
use std::sync::{Arc, Mutex};

/// One writer per login. No audio bytes or history cross into the UI.
#[derive(Default)]
pub struct SoundFeed(Arc<SoundMeter>);

#[derive(Default)]
pub struct SoundMeter {
    frames: std::sync::atomic::AtomicU64,
    left: std::sync::atomic::AtomicU16,
    right: std::sync::atomic::AtomicU16,
}

impl SoundFeed {
    pub fn meter(&self) -> std::sync::Weak<SoundMeter> {
        Arc::downgrade(&self.0)
    }

    /// Publish cumulative peaks for a complete block without waiting on the UI.
    pub fn add(&mut self, frames: u64, left: u16, right: u16) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let Some(total) = self.0.frames.load(SeqCst).checked_add(frames) else {
            return false;
        };
        if frames == 0 || total == u64::MAX {
            return false;
        }
        // The strictly increasing count also versions the pair of peak values.
        self.0.frames.store(u64::MAX, SeqCst);
        self.0.left.fetch_max(left, SeqCst);
        self.0.right.fetch_max(right, SeqCst);
        self.0.frames.store(total, SeqCst);
        true
    }
}

impl SoundMeter {
    /// Skip a concurrent update rather than mixing two blocks or spinning.
    pub fn reading(&self) -> Option<(u64, u16, u16)> {
        use std::sync::atomic::Ordering::SeqCst;
        let count = self.frames.load(SeqCst);
        let peaks = (count, self.left.load(SeqCst), self.right.load(SeqCst));
        (count != u64::MAX && count == self.frames.load(SeqCst)).then_some(peaks)
    }
}

/// Local drive consent, separate from portable profile settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveAccess {
    WritableFolder,
    ReadOnlyFolder,
    SingleFile,
}

/// DOS name advertised for the one directory explicitly granted to an RDP profile.
pub const RDP_SHARE_DOS_NAME: &str = "P:";

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Options {
    pub strict_name: bool,
    /// Request two fixed 1024 × 768 displays. The single-display resolution is retained.
    pub dual_monitor: bool,
    /// Presets override the six manual effects only when previewed or requested.
    #[serde(skip_serializing_if = "LinkProfile::is_manual")]
    pub link: LinkProfile,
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

#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum LinkProfile {
    #[default]
    Manual,
    Low,
    Lan,
}
impl LinkProfile {
    fn is_manual(&self) -> bool {
        *self == Self::Manual
    }
}
impl Options {
    /// Resolve the request on a copy, keeping the saved manual preferences intact.
    #[must_use]
    pub fn effective(self) -> Self {
        let enabled = match self.link {
            LinkProfile::Manual => return self,
            LinkProfile::Low => false,
            LinkProfile::Lan => true,
        };
        Self {
            wallpaper: enabled,
            dragging: enabled,
            animations: enabled,
            styles: enabled,
            smoothing: enabled,
            composition: enabled,
            ..self
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}
impl Default for Options {
    fn default() -> Self {
        Self {
            strict_name: false,
            dual_monitor: false,
            link: LinkProfile::Manual,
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
/// Keep the latest complete desktop. The consumer drains accumulated damage,
/// not a queue of intermediate screenshots. Coordinates are inclusive.
#[derive(Default, Clone)]
pub struct Screen(Arc<Mutex<Surface>>);
#[derive(Default)]
struct Surface {
    frame: Option<Frame>,
    dirty: Option<[u16; 4]>,
}
#[derive(Clone)]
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
pub type Damage = ((u16, u16), [usize; 2], Frame);
impl Screen {
    pub fn update(&self, w: u16, h: u16, rgba: &[u8]) -> bool {
        if !Frame::valid_size(w, h) || rgba.len() != usize::from(w) * usize::from(h) * 4 {
            return false;
        }
        let Ok(mut slot) = self.0.lock() else {
            return false;
        };
        slot.frame = Some(Frame {
            width: w,
            height: h,
            rgba: rgba.into(),
        });
        slot.dirty = Some([0, 0, w - 1, h - 1]);
        true
    }
    /// Copy only changed decoder RGB, ignoring the unused high byte.
    pub fn paint(&self, w: u16, h: u16, src: &[u8], area: [u16; 4]) -> Option<bool> {
        let stride = usize::from(w) * 4;
        if !Frame::valid_size(w, h) || src.len() != stride * usize::from(h) {
            return None;
        }
        let mut slot = self.0.lock().ok()?;
        let full = [0, 0, w - 1, h - 1];
        let fresh = slot
            .frame
            .as_ref()
            .is_none_or(|f| (f.width, f.height) != (w, h));
        if fresh {
            // Pending bounds belong to the old surface, which may have been larger.
            slot.dirty = None;
            slot.frame = Some(Frame {
                width: w,
                height: h,
                rgba: vec![255; src.len()].into(),
            });
        }
        let [l, t, r, b] = area;
        let bounds = if fresh || l > r || t > b || r >= w || b >= h {
            full
        } else {
            area
        };
        let [l, t, r, b] = bounds;
        let dst = &mut slot.frame.as_mut()?.rgba;
        let mut changed = fresh;
        for y in t..=b {
            let start = usize::from(y) * stride + usize::from(l) * 4;
            let end = start + usize::from(r - l + 1) * 4;
            for (out, pixel) in dst[start..end]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src[start..end].as_chunks::<4>().0)
            {
                if out[..3] != pixel[..3] || out[3] != 255 {
                    *out = [pixel[0], pixel[1], pixel[2], 255];
                    changed = true;
                }
            }
        }
        if changed {
            slot.dirty = Some(match slot.dirty {
                None => bounds,
                Some([x, y, z, q]) => [x.min(l), y.min(t), z.max(r), q.max(b)],
            });
        }
        Some(changed)
    }
    pub fn take(&self) -> Option<Frame> {
        let mut slot = self.0.lock().ok()?;
        slot.dirty.take()?;
        slot.frame.clone()
    }
    /// Return the desktop size, texture offset and tightly packed changed pixels.
    pub fn take_damage(&self, texture: Option<(u16, u16)>) -> Option<Damage> {
        let mut slot = self.0.lock().ok()?;
        let [l, t, r, b] = slot.dirty.take()?;
        let f = slot.frame.as_ref()?;
        let size = (f.width, f.height);
        if texture != Some(size) || [l, t, r, b] == [0, 0, f.width - 1, f.height - 1] {
            return Some((size, [0, 0], f.clone()));
        }
        let width = r - l + 1;
        let height = b - t + 1;
        let len = usize::from(width) * 4;
        let mut buf = Vec::with_capacity(len * usize::from(height));
        for y in t..=b {
            let off = (usize::from(y) * usize::from(f.width) + usize::from(l)) * 4;
            buf.extend_from_slice(&f.rgba[off..off + len]);
        }
        Some((
            size,
            [usize::from(l), usize::from(t)],
            Frame {
                width,
                height,
                rgba: buf.into(),
            },
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn burst_merges_tiles_and_resize_forces_full_refresh() {
        let s = Screen::default();
        let mut src = [0; 48];
        let size = Some((4, 3));
        assert_eq!(s.paint(4, 3, &src, [2, 1, 2, 1]), Some(true));
        assert_eq!(s.take_damage(None).unwrap().2.rgba.len(), 48);
        src[20] = 55;
        src[44] = 87;
        for a in [[1, 1, 1, 1], [3, 2, 3, 2]] {
            assert_eq!(s.paint(4, 3, &src, a), Some(true));
        }
        let (_, offset, f) = s.take_damage(size).unwrap();
        assert_eq!(offset, [1, 1]);
        assert_eq!((f.width, f.height), (3, 2));
        assert_eq!((f.rgba[0], f.rgba[20], f.rgba[23]), (55, 87, 255));
        assert!(s.take().is_none());
        src[47] = 18;
        assert_eq!(s.paint(4, 3, &src, [3, 2, 3, 2]), Some(false));
        assert_eq!(s.paint(3, 4, &src, [0, 0, 0, 0]), Some(true));
        assert_eq!(s.take_damage(size).unwrap().2.rgba[44], 87);
    }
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
