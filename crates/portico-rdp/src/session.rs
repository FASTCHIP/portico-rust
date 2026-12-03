//! An owned RDP desktop on the already-approved TLS socket.
mod auth;
mod input;
mod wire;

use std::fmt;
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::rdp::capability_sets::InputFlags;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput, image::DecodedImage};
use portico_model::SecretText;
use portico_model::rdp::{Frame, Input, Screen};
use rustls::{ClientConnection, StreamOwned};

use crate::peer::Trusted;
use wire::{ACTIVE_POLL, Poll, ReadError, Wire};

type TlsStream = StreamOwned<ClientConnection, TcpStream>;
const ACTIVE_WRITE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Credssp,
    Activation,
    Graphics,
    Input,
    Transport,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Credssp => "RDP authentication failed",
            Self::Activation => "RDP activation failed",
            Self::Graphics => "RDP graphics failed",
            Self::Input => "RDP input failed",
            Self::Transport => "RDP transport failed",
        })
    }
}

impl std::error::Error for Failure {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Idle,
    Updated,
    Closed,
}

pub struct Desktop {
    wire: Wire<TlsStream>,
    stage: ActiveStage,
    image: DecodedImage,
    published: Option<Vec<u8>>,
    input: input::Encoder,
    closed: bool,
}

impl Desktop {
    pub fn login(tls: Trusted, username: &str, secret: SecretText) -> Result<Self, Failure> {
        Self::login_with_resolution(tls, username, secret, Default::default())
    }
    pub fn login_with_resolution(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: portico_model::rdp::Resolution,
    ) -> Result<Self, Failure> {
        Self::login_with_options(tls, username, secret, resolution, Default::default())
    }
    pub fn login_with_options(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: portico_model::rdp::Resolution,
        options: portico_model::rdp::Options,
    ) -> Result<Self, Failure> {
        let (wire, ready) = auth::connect(tls, username, secret, resolution, options)?;
        let (width, height) = (ready.desktop_size.width, ready.desktop_size.height);
        if !Frame::valid_size(width, height) {
            return Err(Failure::Graphics);
        }
        wire.stream()
            .sock
            .set_read_timeout(Some(ACTIVE_POLL))
            .map_err(|_| Failure::Transport)?;
        wire.stream()
            .sock
            .set_write_timeout(Some(ACTIVE_WRITE))
            .map_err(|_| Failure::Transport)?;
        let input = input::Encoder {
            fast_path: ready
                .input_flags
                .intersects(InputFlags::FASTPATH_INPUT | InputFlags::FASTPATH_INPUT_2),
            user_channel: ready.user_channel_id,
            io_channel: ready.io_channel_id,
            share_id: ready.share_id,
        };
        let stage = ActiveStageBuilder {
            static_channels: ready.static_channels,
            user_channel_id: ready.user_channel_id,
            io_channel_id: ready.io_channel_id,
            message_channel_id: ready.message_channel_id,
            share_id: ready.share_id,
            compression_type: ready.compression_type,
            enable_server_pointer: false,
            pointer_software_rendering: false,
        }
        .build();
        Ok(Self {
            wire,
            stage,
            image: DecodedImage::new(PixelFormat::RgbA32, width, height),
            published: None,
            input,
            closed: false,
        })
    }

    pub fn size(&self) -> (u16, u16) {
        (self.image.width(), self.image.height())
    }

    pub fn advance(&mut self, screen: &Screen) -> Result<Step, Failure> {
        if self.closed {
            return Ok(Step::Closed);
        }
        let result = self.advance_once(screen);
        if !matches!(result, Ok(Step::Idle | Step::Updated)) {
            self.close();
        }
        result
    }

    fn advance_once(&mut self, screen: &Screen) -> Result<Step, Failure> {
        let action = match self.wire.active(Instant::now() + ACTIVE_POLL) {
            Ok(Poll::Pending) => return Ok(Step::Idle),
            Ok(Poll::Closed) => return Ok(Step::Closed),
            Ok(Poll::Ready(action)) => action,
            Err(ReadError::Invalid) => return Err(Failure::Graphics),
            Err(ReadError::Io) => return Err(Failure::Transport),
        };
        let outputs = self
            .stage
            .process(
                &mut self.image,
                action,
                &self.wire.bytes,
                Some(self.wire.received_at()),
            )
            .map_err(|_| Failure::Graphics)?;
        self.wire.bytes.clear();
        let mut graphics = false;
        for output in outputs {
            match output {
                ActiveStageOutput::ResponseFrame(data) => {
                    self.wire.send(&data).map_err(|_| Failure::Transport)?
                }
                ActiveStageOutput::GraphicsUpdate(_) => graphics = true,
                ActiveStageOutput::Terminate(_) => return Ok(Step::Closed),
                ActiveStageOutput::ServerRedirection(_)
                | ActiveStageOutput::DeactivateAll
                | ActiveStageOutput::MultitransportRequest(_) => return Err(Failure::Activation),
                _ => (),
            }
        }
        if graphics && publish(screen, self.size(), self.image.data(), &mut self.published)? {
            Ok(Step::Updated)
        } else {
            Ok(Step::Idle)
        }
    }

    pub fn input(&mut self, events: &[Input]) -> Result<(), Failure> {
        if self.closed {
            return Err(Failure::Transport);
        }
        let frames = self.input.frames(self.size(), events)?;
        for data in frames {
            if self.wire.send(&data).is_err() {
                self.close();
                return Err(Failure::Transport);
            }
        }
        Ok(())
    }

    fn close(&mut self) {
        self.closed = true;
        let _ = self.wire.stream().sock.shutdown(Shutdown::Both);
    }
}

// Only the RGB channels are meaningful in the decoder. Compare them before
// acquiring the screen mutex: repeats (including alpha-only changes) are idle.
fn publish(
    screen: &Screen,
    (width, height): (u16, u16),
    src: &[u8],
    published: &mut Option<Vec<u8>>,
) -> Result<bool, Failure> {
    if !Frame::valid_size(width, height)
        || src.len() != usize::from(width) * usize::from(height) * 4
    {
        return Err(Failure::Graphics);
    }
    let mut changed = published.is_none();
    let rgba = published.get_or_insert_with(|| vec![255; src.len()]);
    let (dst_pixels, _) = rgba.as_chunks_mut::<4>();
    let (src_pixels, _) = src.as_chunks::<4>();
    for (out, pixel) in dst_pixels.iter_mut().zip(src_pixels) {
        if out[..3] != pixel[..3] {
            out[..3].copy_from_slice(&pixel[..3]);
            changed = true;
        }
    }
    if changed && !screen.update(width, height, rgba) {
        return Err(Failure::Graphics);
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_different_rgb_replaces_the_single_slot_with_opaque_rgba() {
        let screen = Screen::default();
        let mut published = None;
        assert!(
            publish(
                &screen,
                (2, 1),
                &[153, 85, 51, 0, 0, 0, 0, 3],
                &mut published
            )
            .unwrap()
        );
        let first = screen.take().unwrap();
        assert_eq!((first.width, first.height), (2, 1));
        assert_eq!(&*first.rgba, &[153, 85, 51, 255, 0, 0, 0, 255]);
        assert!(
            !publish(
                &screen,
                (2, 1),
                &[153, 85, 51, 19, 0, 0, 0, 9],
                &mut published
            )
            .unwrap()
        );
        assert!(screen.take().is_none());
        assert!(
            publish(
                &screen,
                (2, 1),
                &[152, 85, 51, 2, 1, 3, 2, 0],
                &mut published
            )
            .unwrap()
        );
        assert!(
            publish(
                &screen,
                (2, 1),
                &[154, 85, 51, 2, 1, 3, 2, 0],
                &mut published
            )
            .unwrap()
        );
        assert_eq!(
            &*screen.take().unwrap().rgba,
            &[154, 85, 51, 255, 1, 3, 2, 255]
        );
        assert_eq!(
            publish(&screen, (2049, 1), &[], &mut None),
            Err(Failure::Graphics)
        );
        assert_eq!(
            publish(&screen, (2, 1), &[0; 7], &mut None),
            Err(Failure::Graphics)
        );
    }
}
