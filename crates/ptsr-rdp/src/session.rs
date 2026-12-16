//! An owned RDP desktop on the already-approved TLS socket.
mod audin;
mod auth;
pub mod clipboard;
mod input;
mod printer;
pub use printer::PrintSink;
pub mod rdpdr;
mod reader;
pub use reader::ReaderSource;
mod resize;
mod sound;
mod wire;

pub use audin::{PcmSource, SourceState};
pub use sound::{PcmBlock, PcmSink};

/// The selected audio endpoints for one login. None leaves both off.
pub enum Audio {
    Playback(Box<dyn PcmSink>),
    Input(Box<dyn PcmSource>),
    Duplex {
        source: Box<dyn PcmSource>,
        sink: Box<dyn PcmSink>,
    },
}

use std::fmt;
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

use ironrdp_connector::Sequence;
use ironrdp_connector::connection_activation::{
    ConnectionActivationFactory, ConnectionActivationState,
};
use ironrdp_core::WriteBuf;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::Action;
use ironrdp_pdu::rdp::capability_sets::InputFlags;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput, image::DecodedImage};
use ironrdp_svc::{SvcMessage, SvcProcessorMessages};
use ptsr_model::SecretText;
use ptsr_model::rdp::{Frame, Input, Screen};
use rustls::{ClientConnection, StreamOwned};

pub use clipboard::Cliprdr;
pub use rdpdr::Rdpdr;
pub use resize::{Resize, ResizeError};

use crate::peer::Trusted;
use wire::{ACTIVE_POLL, Poll, ReadError, Wire};

type TlsStream = StreamOwned<ClientConnection, TcpStream>;
const ACTIVE_WRITE: Duration = Duration::from_millis(250);
const REACTIVATION_TIMEOUT: Duration = Duration::from_secs(10);
const REACTIVATION_STEPS: usize = 64;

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

/// Итог предложения локального текста удалённой стороне.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardSend {
    /// Байты Format List действительно ушли в сокет.
    Sent,
    /// Канал ещё не подтвердил готовность: текст уйдёт при Monitor Ready.
    Queued,
    /// Политика или размер текста не позволили предложение.
    Refused(ptsr_model::rdp::clipboard::Refusal),
    /// Канала нет: политика выключена или сеанс закрыт.
    Unavailable,
}

/// What a completed Deactivation-Reactivation Sequence hands back: the values that have
/// to be re-applied to the existing session instead of building a new one.
struct Finalized {
    width: u16,
    height: u16,
    share_id: u32,
    input_flags: InputFlags,
    static_channel_chunk_size: usize,
    enable_server_pointer: bool,
    pointer_software_rendering: bool,
}

pub struct Desktop {
    wire: Wire<TlsStream>,
    stage: ActiveStage,
    image: DecodedImage,
    input: input::Encoder,
    activation: ConnectionActivationFactory,
    io_channel: u16,
    user_channel: u16,
    /// MCS channel IDs of the static virtual channels this session negotiated.
    /// Kept because a Data Indication for one of them must never be handed to the
    /// activation sequence, which decodes no channel payload.
    static_channels: Vec<u16>,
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
        resolution: ptsr_model::rdp::Resolution,
    ) -> Result<Self, Failure> {
        Self::login_with_options(tls, username, secret, resolution, Default::default())
    }
    pub fn login_with_options(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
    ) -> Result<Self, Failure> {
        Self::login_with_share(tls, username, secret, resolution, options, None)
    }

    /// Вход с перенаправленным каталогом. `share` — уже проверенный диск:
    /// корень канонизирован, имя тома задано, поэтому канал объявляется только
    /// тогда, когда вызывающая сторона действительно выбрала каталог.
    pub fn login_with_share(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        share: Option<rdpdr::Drive>,
    ) -> Result<Self, Failure> {
        Self::login_with_channels(tls, username, secret, resolution, options, share, None)
    }

    /// Advertise sound only when this login owns a consumer.
    pub fn login_with_channels(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        share: Option<rdpdr::Drive>,
        pcm: Option<Box<dyn PcmSink>>,
    ) -> Result<Self, Failure> {
        Self::login_with_audio(
            tls,
            username,
            secret,
            resolution,
            options,
            share,
            pcm.map(Audio::Playback),
        )
    }

    pub fn login_with_audio(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        share: Option<rdpdr::Drive>,
        audio: Option<Audio>,
    ) -> Result<Self, Failure> {
        Self::login_with_devices(
            tls,
            username,
            secret,
            resolution,
            options,
            share.map(Rdpdr::new),
            audio,
        )
    }

    /// One RDPDR channel owns all devices explicitly granted for this login.
    pub fn login_with_devices(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        device: Option<Rdpdr>,
        audio: Option<Audio>,
    ) -> Result<Self, Failure> {
        let (wire, ready) =
            auth::connect(tls, username, secret, resolution, options, device, audio)?;
        let (width, height) = (ready.desktop_size.width, ready.desktop_size.height);
        if !Frame::valid_size(width, height) {
            return Err(Failure::Graphics);
        }
        let activation = ready.activation_factory.clone();
        let (io_channel, user_channel) = (ready.io_channel_id, ready.user_channel_id);
        let static_channels: Vec<u16> = ready.static_channels.channel_ids().collect();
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
            input,
            activation,
            io_channel,
            user_channel,
            static_channels,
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
        let result = self.advance_once(screen).and_then(|step| {
            if !matches!(step, Step::Closed) {
                self.send_audio_input()?;
            }
            Ok(step)
        });
        if !matches!(result, Ok(Step::Idle | Step::Updated)) {
            self.close();
        }
        result
    }

    // Pump only after processing the inbound DVC state and sending its replies.
    fn send_audio_input(&mut self) -> Result<(), Failure> {
        let Some(mut channel) = self.stage.get_dvc_mut::<audin::Audin>() else {
            return Ok(());
        };
        let Some(pdus) = channel.processor_mut().pull() else {
            return Ok(());
        };
        let msgs = ironrdp_dvc::encode_dvc_messages(
            channel.channel_id(),
            pdus,
            ironrdp_svc::ChannelFlags::empty(),
        )
        .map_err(|_| Failure::Transport)?;
        let bytes = self
            .stage
            .encode_dvc_messages(msgs)
            .map_err(|_| Failure::Transport)?;
        self.wire.send(&bytes).map_err(|_| Failure::Transport)
    }

    fn advance_once(&mut self, screen: &Screen) -> Result<Step, Failure> {
        // Channel frames the controller preserved during activation come first, in
        // arrival order: the server may have sent the first channel bytes before the
        // session was finalized.
        let action = if let Some(frame) = self.wire.take_pending() {
            self.wire.bytes = frame;
            Action::X224
        } else {
            match self.wire.active(Instant::now() + ACTIVE_POLL) {
                Ok(Poll::Pending) => return Ok(Step::Idle),
                Ok(Poll::Closed) => return Ok(Step::Closed),
                Ok(Poll::Ready(action)) => action,
                Err(ReadError::Invalid) => return Err(Failure::Graphics),
                Err(ReadError::Io) => return Err(Failure::Transport),
            }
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
        let mut graphics: Option<ironrdp_pdu::geometry::InclusiveRectangle> = None;
        for output in outputs {
            match output {
                ActiveStageOutput::ResponseFrame(data) => {
                    self.wire.send(&data).map_err(|_| Failure::Transport)?
                }
                ActiveStageOutput::GraphicsUpdate(rect) => {
                    use ironrdp_pdu::geometry::Rectangle as _;
                    graphics = Some(match graphics {
                        None => rect,
                        Some(prev) => prev.union(&rect),
                    });
                }
                ActiveStageOutput::Terminate(_) => return Ok(Step::Closed),
                // A Server Deactivate All asks for a Deactivation-Reactivation Sequence,
                // not for the end of the session: answer it, drive the activation
                // sequence again and keep the same socket.
                ActiveStageOutput::DeactivateAll => self.reactivate()?,
                ActiveStageOutput::ServerRedirection(_)
                | ActiveStageOutput::MultitransportRequest(_) => return Err(Failure::Activation),
                _ => (),
            }
        }
        if let Some(rect) = graphics
            && publish(
                screen,
                self.size(),
                self.image.data(),
                [rect.left, rect.top, rect.right, rect.bottom],
            )?
        {
            Ok(Step::Updated)
        } else {
            Ok(Step::Idle)
        }
    }

    /// Answers a Server Deactivate All and re-runs capability exchange and connection
    /// finalization on the same socket. Fails closed: no second attempt, no silent retry.
    ///
    /// The answer is silence: both reference clients stay silent on a Server Deactivate
    /// All and wait for the server's Demand Active (ironrdp-connector
    /// connection_activation.rs skips the PDU and stays in the exchange; FreeRDP's
    /// rdp_recv_deactivate_all only transitions state), and the FreeRDP server rejects a
    /// client Deactivate All outright ("Client sent unknown pduType 6",
    /// peer_recv_tpkt_pdu), so an answer PDU here would kill the reactivation.
    fn reactivate(&mut self) -> Result<(), Failure> {
        let deadline = Instant::now() + REACTIVATION_TIMEOUT;
        let mut sequence = self.activation.create();
        let mut output = WriteBuf::new();
        for _ in 0..REACTIVATION_STEPS {
            if Instant::now() >= deadline {
                return Err(Failure::Activation);
            }
            if sequence.next_pdu_hint().is_some() && self.wire.bytes.is_empty() {
                self.wire
                    .read_activation(deadline)
                    .map_err(|_| Failure::Activation)?;
                // Same rule as the first activation: a channel frame is not for the
                // sequence, keep it for the desktop loop.
                if self
                    .wire
                    .carries_static_channel_frame(&self.static_channels)
                {
                    self.wire.stash();
                    continue;
                }
            }
            output.clear();
            let received_at = (!self.wire.bytes.is_empty()).then(|| self.wire.received_at());
            sequence
                .step(&self.wire.bytes, received_at, &mut output)
                .map_err(|_| Failure::Activation)?;
            self.wire.bytes.clear();
            if Instant::now() >= deadline || output.filled().len() > wire::MAX_RDP_PDU {
                return Err(Failure::Activation);
            }
            self.wire
                .send(output.filled())
                .map_err(|_| Failure::Transport)?;
            match sequence.connection_activation_state() {
                ConnectionActivationState::Finalized {
                    desktop_size,
                    share_id,
                    input_flags,
                    static_channel_chunk_size,
                    enable_server_pointer,
                    pointer_software_rendering,
                    ..
                } => {
                    return self.rebuilt(Finalized {
                        width: desktop_size.width,
                        height: desktop_size.height,
                        share_id,
                        input_flags,
                        static_channel_chunk_size,
                        enable_server_pointer,
                        pointer_software_rendering,
                    });
                }
                ConnectionActivationState::Redirected { .. } => return Err(Failure::Activation),
                ConnectionActivationState::Consumed => return Err(Failure::Activation),
                ConnectionActivationState::CapabilitiesExchange
                | ConnectionActivationState::ConnectionFinalization { .. } => (),
            }
        }
        Err(Failure::Activation)
    }

    fn rebuilt(&mut self, finalized: Finalized) -> Result<(), Failure> {
        let Finalized {
            width,
            height,
            share_id,
            input_flags,
            static_channel_chunk_size,
            enable_server_pointer,
            pointer_software_rendering,
        } = finalized;
        if !Frame::valid_size(width, height) {
            return Err(Failure::Graphics);
        }
        if !self.stage.reactivate(
            self.io_channel,
            self.user_channel,
            share_id,
            enable_server_pointer,
            pointer_software_rendering,
            static_channel_chunk_size,
        ) {
            return Err(Failure::Activation);
        }
        self.input.fast_path =
            input_flags.intersects(InputFlags::FASTPATH_INPUT | InputFlags::FASTPATH_INPUT_2);
        self.input.share_id = share_id;
        if self.size() != (width, height) {
            // A new size invalidates both the decoder buffer and the repeat detector.
            self.image = DecodedImage::new(PixelFormat::RgbA32, width, height);
        }
        Ok(())
    }

    /// Текстовый канал буфера обмена, если он объявлен в этом сеансе.
    ///
    /// `None` означает, что политика выключена и канал не объявлялся: отдать
    /// или принять текст некуда.
    pub fn clipboard_channel(&mut self) -> Option<&mut Cliprdr> {
        self.stage.get_svc_processor_mut::<Cliprdr>()
    }

    /// Канал перенаправленного диска, если он объявлен в этом сеансе.
    ///
    /// `None` означает, что каталог не выбирался и канал не объявлялся: сервер
    /// не сможет открыть на нашей стороне ни одного файла.
    pub fn drive_channel(&mut self) -> Option<&mut Rdpdr> {
        self.stage
            .get_svc_processor_mut::<Rdpdr>()
            .filter(|channel| channel.drive().is_some())
    }

    /// Состояние канала диска по имени состояния, либо `None` без канала.
    pub fn drive_state(&mut self) -> Option<&'static str> {
        self.drive_channel().map(|channel| channel.state())
    }

    /// Whether the redirected drive finished its handshake and may serve files.
    /// `false` also means no drive was configured: nothing is advertised then.
    pub fn drive_ready(&mut self) -> bool {
        self.drive_channel().is_some_and(|channel| channel.ready())
    }

    /// Предлагает локальный текст удалённой стороне.
    ///
    /// Своего сообщения у канала нет: сервер присылает данные только по запросу,
    /// а запрос делает после Format List. Поэтому байты Format List уходят здесь
    /// же. `Queued` означает, что канал ещё не подтвердил готовность и текст
    /// будет объявлен при Monitor Ready — байтов пока не ушло.
    pub fn clipboard_offer(&mut self, text: &str) -> ClipboardSend {
        if self.closed {
            return ClipboardSend::Unavailable;
        }
        let Some(channel) = self.stage.get_svc_processor_mut::<Cliprdr>() else {
            return ClipboardSend::Unavailable;
        };
        if let Err(refusal) = channel.offer(text) {
            return ClipboardSend::Refused(refusal);
        }
        let pdus = channel.announce();
        if pdus.is_empty() {
            return ClipboardSend::Queued;
        }
        let messages: Vec<SvcMessage> = pdus.into_iter().map(SvcMessage::from).collect();
        let bytes = match self
            .stage
            .process_svc_processor_messages(SvcProcessorMessages::<Cliprdr>::new(messages))
        {
            Ok(bytes) => bytes,
            Err(_) => return ClipboardSend::Unavailable,
        };
        match self.wire.send(&bytes) {
            Ok(()) => ClipboardSend::Sent,
            Err(_) => {
                self.close();
                ClipboardSend::Unavailable
            }
        }
    }

    /// Текст, принятый от удалённой стороны; отдаётся один раз.
    pub fn clipboard_text(&mut self) -> Option<String> {
        self.stage
            .get_svc_processor_mut::<Cliprdr>()
            .and_then(Cliprdr::take_incoming)
    }

    /// Whether the server offered the Display Control channel and its capabilities.
    ///
    /// `None` means the negotiated session has no such channel; a resize request would
    /// have nowhere to go, so callers can keep the current size without guessing.
    pub fn display_control_ready(&mut self) -> Option<bool> {
        self.stage.display_control_ready()
    }

    /// Asks the server to switch to `width` x `height` through Display Control.
    ///
    /// Returns [`Resize::Unavailable`] when the channel is missing or not ready yet and
    /// [`Resize::Invalid`] for a size the protocol or this client cannot present. Only
    /// [`Resize::Sent`] means the request reached the socket; the frame itself proves the
    /// change.
    pub fn request_resize(&mut self, width: u16, height: u16) -> Resize {
        let (width, height) = match resize::validate(width, height) {
            Ok(size) => size,
            Err(error) => return Resize::Invalid(error),
        };
        if self.closed {
            return Resize::Unavailable;
        }
        match self.stage.encode_resize(width, height, None, None) {
            None => Resize::Unavailable,
            Some(Err(_)) => Resize::Unavailable,
            Some(Ok(data)) => match self.wire.send(&data) {
                Ok(()) => Resize::Sent,
                Err(_) => {
                    self.close();
                    Resize::Unavailable
                }
            },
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

fn publish(
    screen: &Screen,
    (w, h): (u16, u16),
    src: &[u8],
    area: [u16; 4],
) -> Result<bool, Failure> {
    screen.paint(w, h, src, area).ok_or(Failure::Graphics)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_different_rgb_replaces_the_single_slot_with_opaque_rgba() {
        let screen = Screen::default();
        let published = [0, 0, 1, 0];
        assert!(publish(&screen, (2, 1), &[153, 85, 51, 0, 0, 0, 0, 3], published).unwrap());
        let first = screen.take().unwrap();
        assert_eq!((first.width, first.height), (2, 1));
        assert_eq!(&*first.rgba, &[153, 85, 51, 255, 0, 0, 0, 255]);
        assert!(!publish(&screen, (2, 1), &[153, 85, 51, 19, 0, 0, 0, 9], published).unwrap());
        assert!(screen.take().is_none());
        assert!(publish(&screen, (2, 1), &[152, 85, 51, 2, 1, 3, 2, 0], published).unwrap());
        assert!(publish(&screen, (2, 1), &[154, 85, 51, 2, 1, 3, 2, 0], published).unwrap());
        assert_eq!(
            &*screen.take().unwrap().rgba,
            &[154, 85, 51, 255, 1, 3, 2, 255]
        );
        assert_eq!(
            publish(&screen, (2049, 1), &[], published),
            Err(Failure::Graphics)
        );
        assert_eq!(
            publish(&screen, (2, 1), &[0; 7], published),
            Err(Failure::Graphics)
        );
    }
}
