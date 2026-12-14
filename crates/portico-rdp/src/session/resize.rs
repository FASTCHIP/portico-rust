//! Client monitor resize requests over the Display Control channel.
//!
//! The wire format is MS-RDPEDISP's client monitor layout: `width` must be even and
//! both sides start at 200 pixels. The protocol cap is 8192, but the client can only
//! present what [`Frame::valid_size`] accepts, so a size outside that window is refused
//! here instead of asking the server for a frame this client cannot show.
use std::fmt;

/// MS-RDPEDISP 2.2.2.2.1: the smallest accepted side, for width and height alike.
const MIN_SIDE: u16 = 200;
/// Largest frame the shared frame buffer accepts (`Frame::valid_size` upper bounds).
const MAX_WIDTH: u16 = 2048;
const MAX_HEIGHT: u16 = 1536;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResizeError {
    WidthOdd,
    WidthTooSmall,
    WidthTooLarge,
    HeightTooSmall,
    HeightTooLarge,
}

impl fmt::Display for ResizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WidthOdd => "resize width must be even",
            Self::WidthTooSmall => "resize width is below 200 pixels",
            Self::WidthTooLarge => "resize width is above what this client can show",
            Self::HeightTooSmall => "resize height is below 200 pixels",
            Self::HeightTooLarge => "resize height is above what this client can show",
        })
    }
}

impl std::error::Error for ResizeError {}

/// Outcome of a resize attempt. `Unavailable` means the server did not offer Display
/// Control: the request was not sent, and the caller may keep the current size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resize {
    Sent,
    Unavailable,
    Invalid(ResizeError),
}

pub(super) fn validate(width: u16, height: u16) -> Result<(u32, u32), ResizeError> {
    if !width.is_multiple_of(2) {
        return Err(ResizeError::WidthOdd);
    }
    if width < MIN_SIDE {
        return Err(ResizeError::WidthTooSmall);
    }
    if width > MAX_WIDTH {
        return Err(ResizeError::WidthTooLarge);
    }
    if height < MIN_SIDE {
        return Err(ResizeError::HeightTooSmall);
    }
    if height > MAX_HEIGHT {
        return Err(ResizeError::HeightTooLarge);
    }
    Ok((u32::from(width), u32::from(height)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use portico_model::rdp::Frame;

    #[test]
    fn accepts_only_even_sides_within_the_displayable_window() {
        assert_eq!(validate(200, 200), Ok((200, 200)));
        assert_eq!(validate(1024, 768), Ok((1024, 768)));
        assert_eq!(validate(MAX_WIDTH, MAX_HEIGHT), Ok((2048, 1536)));
        // An odd height is allowed by the protocol: only the width must be even.
        assert_eq!(validate(800, 601), Ok((800, 601)));
    }

    #[test]
    fn bounds_match_the_shared_frame_buffer() {
        assert!(Frame::valid_size(MAX_WIDTH, MAX_HEIGHT));
        assert!(!Frame::valid_size(MAX_WIDTH + 1, MAX_HEIGHT));
        assert!(!Frame::valid_size(MAX_WIDTH, MAX_HEIGHT + 1));
    }

    #[test]
    fn rejects_every_side_the_client_cannot_honour() {
        for (width, height, error) in [
            (198, 768, ResizeError::WidthTooSmall),
            (199, 768, ResizeError::WidthOdd),
            (201, 768, ResizeError::WidthOdd),
            (MAX_WIDTH + 2, 768, ResizeError::WidthTooLarge),
            (1024, 199, ResizeError::HeightTooSmall),
            (1024, MAX_HEIGHT + 1, ResizeError::HeightTooLarge),
            (0, 0, ResizeError::WidthTooSmall),
            (1, 768, ResizeError::WidthOdd),
            (u16::MAX - 1, 768, ResizeError::WidthTooLarge),
        ] {
            assert_eq!(validate(width, height), Err(error), "{width}x{height}");
        }
    }

    #[test]
    fn odd_width_is_reported_before_its_range_so_the_wire_rule_wins() {
        assert_eq!(validate(201, 768), Err(ResizeError::WidthOdd));
        assert_eq!(validate(9001, 768), Err(ResizeError::WidthOdd));
    }
}
