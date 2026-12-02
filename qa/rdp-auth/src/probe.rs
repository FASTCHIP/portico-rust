use std::io::{self, Read, Write};
use std::path::Path;

use ironrdp_blocking::{Framed, connect_finalize, mark_as_upgraded, skip_connect_begin};
use ironrdp_connector::credssp::CredsspSequence;
use ironrdp_connector::sspi::{
    self,
    generator::{GeneratorState, NetworkRequest},
    network_client::NetworkClient,
};
use ironrdp_connector::{
    ClientConnector, ClientConnectorState, Config, Credentials, DesktopSize, Sequence, ServerName,
};
use ironrdp_core::WriteBuf;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::gcc::{ConnectionType, KeyboardType};
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
use ironrdp_pdu::nego::SecurityProtocol;
use ironrdp_pdu::rdp::capability_sets::{MajorPlatformType, RailSupportLevel};
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput, image::DecodedImage};
use picky_asn1_x509::{Certificate, PublicKey};

use crate::gate::{Error as GateError, NlaMode, VerifiedTls, with_verified_loopback_tls};

pub enum Error {
    Gate(GateError),
    Setup,
    Secret,
    Credssp,
    Connect,
    Frame,
    Input,
}

// There is no KDC, DNS, HTTP or other network route in this proof.
struct DenyNetwork;
impl NetworkClient for DenyNetwork {
    fn send(&self, _: &NetworkRequest) -> sspi::Result<Vec<u8>> {
        Err(sspi::Error::new(
            sspi::ErrorKind::UnsupportedFunction,
            "external authentication network is disabled",
        ))
    }
}

fn configuration() -> Config {
    Config {
        desktop_size: DesktopSize {
            width: 1024,
            height: 768,
        },
        monitor_layout: None,
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        // Match the request already sent by Portico. The gate rejects SSL-only
        // confirms and the exact protocol is checked again before CredSSP.
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword {
            username: String::new(),
            password: String::new(),
        },
        domain: None,
        client_build: 0,
        client_name: "portico-qa".into(),
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        connection_type: ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
        platform: MajorPlatformType::WINDOWS,
        hardware_id: None,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        enable_audio_capture: false,
        performance_flags: Default::default(),
        license_cache: None,
        timezone_info: Default::default(),
        compression_type: None,
        enable_server_pointer: false,
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
    }
}

pub fn run(
    port: u16,
    profile: &Path,
    username: String,
    read_secret: impl FnOnce() -> io::Result<String>,
    observe: impl FnMut(&str) -> io::Result<()>,
) -> Result<(), Error> {
    with_verified_loopback_tls(port, profile, |tls| {
        run_verified(tls, username, read_secret, observe)
    })
    .map_err(Error::Gate)?
}

fn run_verified(
    tls: &mut VerifiedTls,
    username: String,
    read_secret: impl FnOnce() -> io::Result<String>,
    mut observe: impl FnMut(&str) -> io::Result<()>,
) -> Result<(), Error> {
    let mode = tls.mode();
    let stream = &mut tls._stream;
    let cert = stream
        .conn
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or(Error::Setup)?;
    let cert: Certificate = picky_asn1_der::from_bytes(cert.as_ref()).map_err(|_| Error::Setup)?;
    let PublicKey::Rsa(key) = cert
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
    else {
        return Err(Error::Setup);
    };
    // CredSSP binds to subjectPublicKey's contents (PKCS#1 for RSA), not to the full SPKI.
    let key = picky_asn1_der::to_vec(&key.0).map_err(|_| Error::Setup)?;
    let mut connector = ClientConnector::new(
        configuration(),
        stream.sock.local_addr().map_err(|_| Error::Setup)?,
    );
    let mut buf = WriteBuf::new();
    connector
        .step_no_input(&mut buf)
        .map_err(|_| Error::Setup)?;
    // Consume the actual X.224 confirm already read on this very socket.
    buf.clear();
    connector
        .step(&tls._confirm, None, &mut buf)
        .map_err(|_| Error::Setup)?;
    let selected = match mode {
        NlaMode::Hybrid => SecurityProtocol::HYBRID,
        NlaMode::HybridEx => SecurityProtocol::HYBRID_EX,
    };
    if !matches!(connector.state, ClientConnectorState::EnhancedSecurityUpgrade { selected_protocol } if selected_protocol == selected)
    {
        return Err(Error::Setup);
    }
    let begin = skip_connect_begin(&mut connector);
    let upgraded = mark_as_upgraded(begin, &mut connector);
    if !connector.should_perform_credssp() {
        return Err(Error::Setup);
    }
    observe(&format!("RDP_PIN_VERIFIED {mode}")).map_err(|_| Error::Setup)?;
    // This is the only password-source call. No credential exists before this point.
    let credentials = Credentials::UsernamePassword {
        username: username.clone(),
        password: read_secret().map_err(|_| Error::Secret)?,
    };
    let mut wire = Framed::new(FlushWrites(&mut tls._stream));
    let server_name = ServerName::new("localhost");
    credssp(&mut wire, credentials, selected, server_name.clone(), key)?;
    connector.mark_credssp_as_done();
    // Do not resend the password in IronRDP's subsequent Client Info PDU.
    connector.config.credentials = Credentials::UsernamePassword {
        username,
        password: String::new(),
    };
    let ready = connect_finalize(
        upgraded,
        connector,
        &mut wire,
        &mut DenyNetwork,
        server_name,
        Vec::new(),
        None,
    )
    .and_then(|outcome| outcome.into_connected())
    .map_err(|_| Error::Connect)?;
    observe("RDP_CLIENT_ACTIVATED").map_err(|_| Error::Connect)?;
    let size = ready.desktop_size;
    if !matches!((size.width, size.height), (1024, 768)) {
        return Err(Error::Frame);
    }
    let mut stage = ActiveStageBuilder {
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
    let mut image = DecodedImage::new(PixelFormat::RgbA32, size.width, size.height);
    for (index, red) in [153, 152, 153].into_iter().enumerate() {
        let (rgb0, rgb6) = await_tile(&mut wire, &mut stage, &mut image, red)?;
        observe(&format!(
            "RDP_FRAME {index} {}x{} {rgb0:06x} {rgb6:06x}",
            size.width, size.height
        ))
        .map_err(|_| Error::Frame)?;
        let key = |flags| FastPathInputEvent::KeyboardEvent(flags, 30);
        let mouse = |flags, units, x, y| {
            FastPathInputEvent::MouseEvent(MousePdu {
                flags,
                number_of_wheel_rotation_units: units,
                x_position: x,
                y_position: y,
            })
        };
        let wheel = |units| mouse(PointerFlags::VERTICAL_WHEEL, units, 0, 0);
        let events = match index {
            0 => vec![
                key(KeyboardFlags::empty()),
                key(KeyboardFlags::RELEASE),
                mouse(PointerFlags::MOVE, 0, 37, 45),
                wheel(120),
            ],
            1 => vec![wheel(-120)],
            _ => break,
        };
        let outputs = stage
            .process_fastpath_input(&mut image, &events)
            .map_err(|_| Error::Input)?;
        dispatch(&mut wire, outputs).map_err(|_| Error::Input)?;
    }
    Ok(())
}

fn credssp<S: Read + Write>(
    wire: &mut Framed<S>,
    credentials: Credentials,
    selected: SecurityProtocol,
    server_name: ServerName,
    key: Vec<u8>,
) -> Result<(), Error> {
    // No Kerberos configuration: IronRDP selects NTLM directly. A suspended
    // network request is refused rather than resolved by the host or retried.
    let (mut sequence, mut request) =
        CredsspSequence::init(credentials, None, selected, server_name, key, None)
            .map_err(|_| Error::Credssp)?;
    let mut buffer = WriteBuf::new();
    for _ in 0..16 {
        let state = match sequence.process_ts_request(request).start() {
            GeneratorState::Completed(result) => result.map_err(|_| Error::Credssp)?,
            GeneratorState::Suspended(_) => return Err(Error::Credssp),
        };
        buffer.clear();
        let written = sequence
            .handle_process_result(state, &mut buffer)
            .map_err(|_| Error::Credssp)?;
        if !written.is_nothing() {
            wire.write_all(buffer.filled())
                .map_err(|_| Error::Credssp)?;
        }
        let Some(hint) = sequence.next_pdu_hint() else {
            return Ok(());
        };
        let response = wire.read_by_hint(hint).map_err(|_| Error::Credssp)?;
        let Some(next) = sequence
            .decode_server_message(&response)
            .map_err(|_| Error::Credssp)?
        else {
            return Ok(());
        };
        request = next;
    }
    Err(Error::Credssp)
}

fn await_tile<S: Read + Write>(
    wire: &mut Framed<S>,
    stage: &mut ActiveStage,
    image: &mut DecodedImage,
    red: u8,
) -> Result<(u32, u32), Error> {
    for _ in 0..64 {
        let (action, bytes) = wire.read_pdu().map_err(|_| Error::Frame)?;
        let updates = stage
            .process(image, action, &bytes, wire.last_read_at())
            .map_err(|_| Error::Frame)?;
        if dispatch(wire, updates).map_err(|_| Error::Frame)? {
            let rgb_at = |x: usize, y: usize| {
                let offset = 4 * (y * usize::from(image.width()) + x);
                let p = &image.data()[offset..offset + 3];
                u32::from_be_bytes([0, p[0], p[1], p[2]])
            };
            let pixels = (rgb_at(0, 0), rgb_at(6, 6));
            if pixels
                == (
                    u32::from_be_bytes([0, red, 85, 51]),
                    u32::from_be_bytes([0, red + 1, 86, 51]),
                )
            {
                return Ok(pixels);
            }
        }
    }
    Err(Error::Frame)
}

fn dispatch<S: Write>(wire: &mut Framed<S>, outputs: Vec<ActiveStageOutput>) -> io::Result<bool> {
    let mut graphics = false;
    for output in outputs {
        match output {
            ActiveStageOutput::ResponseFrame(data) if !data.is_empty() => wire.write_all(&data)?,
            ActiveStageOutput::GraphicsUpdate(_) => graphics = true,
            ActiveStageOutput::Terminate(_)
            | ActiveStageOutput::ServerRedirection(_)
            | ActiveStageOutput::DeactivateAll => {
                return Err(io::Error::other("connection changed"));
            }
            _ => {}
        }
    }
    Ok(graphics)
}

struct FlushWrites<S>(S);
impl<S: Read> Read for FlushWrites<S> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.0.read(data)
    }
}
impl<S: Write> Write for FlushWrites<S> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write(data)
    }
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.0.write_all(data)?;
        self.0.flush()
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
