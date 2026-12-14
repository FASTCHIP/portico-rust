//! One-shot loopback CredSSP: TLS with the pinned leaf, then one NTLMv2 logon.
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use portico_rdp::credssp::ntlm;
use portico_rdp::credssp::{self, CredsspError, LogonFailure, TsRequest};
use portico_rdp::{Error, Identity, NlaMode, Protocol, credssp_loopback};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

const REQUEST: [u8; 19] = [
    3, 0, 0, 19, 14, 0xe0, 0, 0, 0, 0, 0, 1, 0, 8, 0, 11, 0, 0, 0,
];
const HYBRID_CONFIRM: [u8; 19] = [3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0];
const TIMEOUT: Duration = Duration::from_secs(5);
const PIN_FILE: &str = "server-cert.der";
const USER: &str = "operator17";
const DOMAIN: &str = "PORTICO";
const PASSWORD: &str = "Portico!17-test";
const SERVER_CHALLENGE: [u8; 8] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
const REJECTION: u32 = 0xc000_006d;

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "portico-credssp-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("create test profile: {err}"),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn pin_path(&self) -> PathBuf {
        self.0.join(PIN_FILE)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Endpoint {
    leaf: CertificateDer<'static>,
    config: Arc<ServerConfig>,
}

impl Endpoint {
    fn new() -> Self {
        let signing_key = rcgen::KeyPair::generate().expect("generate test key");
        let mut params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        params.serial_number = Some(1u64.into());
        let leaf = params.self_signed(&signing_key).unwrap().der().clone();
        let key = PrivatePkcs8KeyDer::from(signing_key.serialize_der());
        let mut config = ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("configure fixture TLS versions")
        .with_no_client_auth()
        .with_single_cert(vec![leaf.clone()], key.into())
        .expect("configure fixture leaf and key");
        config.send_tls13_tickets = 0;
        config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        Self {
            leaf,
            config: Arc::new(config),
        }
    }
}

fn listen() -> TcpListener {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn accept(listener: &TcpListener) -> TcpStream {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match listener.accept() {
            Ok((socket, remote)) => {
                assert!(remote.ip().is_loopback());
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(TIMEOUT)).unwrap();
                socket.set_write_timeout(Some(TIMEOUT)).unwrap();
                return socket;
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => panic!("fixture did not accept a loopback connection: {err}"),
        }
    }
}

fn target_info() -> Vec<u8> {
    let mut info = vec![0x02, 0x00, 0x0e, 0x00];
    for unit in DOMAIN.encode_utf16() {
        info.extend_from_slice(&unit.to_le_bytes());
    }
    info.extend_from_slice(&[0x01, 0x00, 0x14, 0x00]);
    for unit in USER.encode_utf16() {
        info.extend_from_slice(&unit.to_le_bytes());
    }
    info.extend_from_slice(&[0, 0, 0, 0]);
    info
}

fn challenge_message(target_info: &[u8], challenge: [u8; 8]) -> Vec<u8> {
    let flags = ntlm::NEGOTIATE_UNICODE
        | ntlm::REQUEST_TARGET
        | ntlm::NEGOTIATE_NTLM
        | ntlm::NEGOTIATE_ALWAYS_SIGN
        | ntlm::NEGOTIATE_EXTENDED_SESSION_SECURITY
        | ntlm::NEGOTIATE_TARGET_INFO;
    let mut message = Vec::new();
    message.extend_from_slice(b"NTLMSSP\0");
    message.extend_from_slice(&2u32.to_le_bytes());
    message.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
    message.extend_from_slice(&flags.to_le_bytes());
    message.extend_from_slice(&challenge);
    message.extend_from_slice(&[0; 8]);
    message.extend_from_slice(&(target_info.len() as u16).to_le_bytes());
    message.extend_from_slice(&(target_info.len() as u16).to_le_bytes());
    message.extend_from_slice(&48u32.to_le_bytes());
    message.extend_from_slice(target_info);
    message
}

#[derive(Debug)]
enum PeerOutcome {
    Authenticated,
    Rejected,
    NoApplicationData,
}

/// Serve one client: X.224, TLS, then NEGOTIATE / CHALLENGE / AUTHENTICATE.
fn serve(
    listener: TcpListener,
    config: Arc<ServerConfig>,
    leaf: CertificateDer<'static>,
    expected_password: &'static str,
    rejection: u32,
) -> PeerOutcome {
    let mut socket = accept(&listener);
    let mut request = [0; REQUEST.len()];
    if socket.read_exact(&mut request).is_err() {
        return PeerOutcome::NoApplicationData;
    }
    assert_eq!(&request, &REQUEST);
    socket.write_all(&HYBRID_CONFIRM).expect("send confirm");
    let mut tls = StreamOwned::new(
        ServerConnection::new(config).expect("fixture TLS state"),
        socket,
    );
    let info = target_info();
    let Ok(negotiate) = credssp::read_message(&mut tls) else {
        return PeerOutcome::NoApplicationData;
    };
    let Some(token) = negotiate.nego.as_deref() else {
        panic!("client sent no NEGO token");
    };
    assert_eq!(negotiate.version, 6);
    assert_eq!(&token[..8], &b"NTLMSSP\0"[..]);
    assert_eq!(
        negotiate.auth, None,
        "client sent authInfo before the challenge"
    );
    tls.write_all(
        &TsRequest {
            version: 6,
            nego: Some(challenge_message(&info, SERVER_CHALLENGE)),
            ..TsRequest::default()
        }
        .encode()
        .expect("encode challenge"),
    )
    .expect("send challenge");

    let authenticated = credssp::read_message(&mut tls).expect("client AUTHENTICATE");
    let Some(token) = authenticated.nego.as_deref() else {
        panic!("client sent no AUTHENTICATE token");
    };
    let message = ntlm::Authenticate::parse(token).expect("parse AUTHENTICATE");
    assert_eq!(message.user, utf16(USER));
    assert_eq!(message.domain, utf16(DOMAIN));

    let nonce = authenticated.nonce.clone().expect("clientNonce");
    let key = ntlm::subject_public_key(leaf.as_ref()).expect("server key");
    let pubkey = authenticated.pubkey.clone().expect("pubKeyAuth");
    assert_eq!(
        pubkey,
        ntlm::client_to_server_binding_hash(&nonce, &key).to_vec(),
        "pubKeyAuth must bind the nonce and the server public key"
    );

    // The blob carries the client timestamp and challenge; recompute the proof.
    assert!(message.nt.len() > 16);
    let mut timestamp = [0u8; 8];
    timestamp.copy_from_slice(&message.nt[24..32]);
    let mut client_challenge = [0u8; 8];
    client_challenge.copy_from_slice(&message.nt[32..40]);
    let ntowf = ntlm::ntowf_v2(USER, DOMAIN, expected_password);
    let (expected, _) = ntlm::nt_v2_response(
        &ntowf,
        &SERVER_CHALLENGE,
        &info,
        u64::from_le_bytes(timestamp),
        &client_challenge,
    )
    .expect("recompute the response");
    let accepted = message.nt == expected;
    tls.write_all(
        &TsRequest {
            version: 6,
            error: Some(if accepted { 0 } else { rejection }),
            ..TsRequest::default()
        }
        .encode()
        .expect("encode result"),
    )
    .expect("send result");
    let _ = tls.flush();
    if accepted {
        PeerOutcome::Authenticated
    } else {
        PeerOutcome::Rejected
    }
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn run(
    profile: &Profile,
    endpoint: &Endpoint,
    password: &'static str,
    source_pin: &CertificateDer<'static>,
) -> (Result<portico_rdp::Outcome, Error>, PeerOutcome, usize) {
    run_with(profile, endpoint, password, source_pin, REJECTION)
}

fn run_with(
    profile: &Profile,
    endpoint: &Endpoint,
    password: &'static str,
    source_pin: &CertificateDer<'static>,
    rejection: u32,
) -> (Result<portico_rdp::Outcome, Error>, PeerOutcome, usize) {
    fs::write(profile.pin_path(), source_pin.as_ref()).unwrap();
    let listener = listen();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::clone(&endpoint.config);
    let leaf = endpoint.leaf.clone();
    let peer = thread::spawn(move || serve(listener, config, leaf, password, rejection));
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let result = credssp_loopback(
        port,
        profile.path(),
        &Identity {
            user: USER.to_owned(),
            domain: DOMAIN.to_owned(),
            protocol: Protocol::Ntlm,
        },
        move || {
            counter.fetch_add(1, Ordering::SeqCst);
            PASSWORD.to_owned()
        },
    );
    let outcome = peer.join().expect("fixture thread panicked");
    (result, outcome, calls.load(Ordering::SeqCst))
}

#[test]
fn logon_completes_with_a_pinned_leaf_and_a_verified_ntlmv2_response() {
    let endpoint = Endpoint::new();
    let profile = Profile::new();
    let (result, peer, calls) = run(&profile, &endpoint, PASSWORD, &endpoint.leaf);
    let outcome = result.expect("credssp logon");
    assert_eq!(outcome.mode(), NlaMode::Hybrid);
    assert_eq!(calls, 1, "the password source must be called exactly once");
    assert!(matches!(peer, PeerOutcome::Authenticated));
}

#[test]
fn a_wrong_server_password_is_reported_as_a_rejection() {
    let endpoint = Endpoint::new();
    let profile = Profile::new();
    let (result, peer, calls) = run(&profile, &endpoint, "Not-The-Password", &endpoint.leaf);
    match result {
        Err(Error::Credssp(CredsspError::ServerRejected(code))) => assert_eq!(code, REJECTION),
        other => panic!("expected a server rejection, got {other:?}"),
    }
    assert_eq!(calls, 1);
    assert!(matches!(peer, PeerOutcome::Rejected));
}

#[test]
fn a_changed_leaf_stops_the_exchange_before_the_password_is_read() {
    let pinned = Endpoint::new();
    let serving = Endpoint::new();
    assert_ne!(pinned.leaf, serving.leaf);
    let profile = Profile::new();
    let (result, peer, calls) = run(&profile, &serving, PASSWORD, &pinned.leaf);
    match result {
        Err(Error::CertificateRejected(_)) => {}
        other => panic!("expected a certificate rejection, got {other:?}"),
    }
    assert_eq!(
        calls, 0,
        "the password source ran without a verified certificate"
    );
    assert!(
        matches!(peer, PeerOutcome::NoApplicationData),
        "the server saw CredSSP bytes before the certificate was accepted"
    );
}

#[test]
fn a_replayed_response_does_not_verify_against_another_challenge() {
    let info = target_info();
    let ntowf = ntlm::ntowf_v2(USER, DOMAIN, PASSWORD);
    let client_challenge = [0x10; 8];
    let (response, _) = ntlm::nt_v2_response(
        &ntowf,
        &SERVER_CHALLENGE,
        &info,
        132_742_800_000_000_000,
        &client_challenge,
    )
    .expect("well formed response");
    let (other, _) = ntlm::nt_v2_response(
        &ntowf,
        &[0xff; 8],
        &info,
        132_742_800_000_000_000,
        &client_challenge,
    )
    .expect("well formed response");
    assert_ne!(response, other);
    let mut message = Vec::new();
    message.extend_from_slice(b"NTLMSSP\0");
    message.extend_from_slice(&3u32.to_le_bytes());
    let mut offset = 64u32;
    for field in [&[0u8; 24][..], &response[..], &[], &[], &[], &[]] {
        message.extend_from_slice(&(field.len() as u16).to_le_bytes());
        message.extend_from_slice(&(field.len() as u16).to_le_bytes());
        message.extend_from_slice(&offset.to_le_bytes());
        offset += field.len() as u32;
    }
    message.extend_from_slice(&0u32.to_le_bytes());
    for field in [&[0u8; 24][..], &response[..], &[], &[], &[], &[]] {
        message.extend_from_slice(field);
    }
    let parsed = ntlm::Authenticate::parse(&message).expect("parse replayed response");
    assert_eq!(parsed.nt, response.to_vec());
    let mut timestamp = [0u8; 8];
    timestamp.copy_from_slice(&parsed.nt[24..32]);
    let (recomputed, _) = ntlm::nt_v2_response(
        &ntowf,
        &SERVER_CHALLENGE,
        &info,
        u64::from_le_bytes(timestamp),
        &client_challenge,
    )
    .expect("recompute");
    assert_eq!(recomputed, parsed.nt, "the same challenge must verify");
    let mut wrong = [0u8; 8];
    wrong.copy_from_slice(&parsed.nt[24..32]);
    let (mismatch, _) = ntlm::nt_v2_response(
        &ntowf,
        &[0xff; 8],
        &info,
        u64::from_le_bytes(wrong),
        &client_challenge,
    )
    .expect("recompute");
    assert_ne!(mismatch, parsed.nt, "another challenge must not verify");
}

#[test]
fn a_truncated_final_message_is_reported_without_panicking() {
    let endpoint = Endpoint::new();
    let profile = Profile::new();
    fs::write(profile.pin_path(), endpoint.leaf.as_ref()).unwrap();
    let listener = listen();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::clone(&endpoint.config);
    let peer = thread::spawn(move || {
        let mut socket = accept(&listener);
        let mut request = [0; REQUEST.len()];
        socket.read_exact(&mut request).unwrap();
        socket.write_all(&HYBRID_CONFIRM).unwrap();
        let mut tls = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
        let info = target_info();
        let _ = credssp::read_message(&mut tls).expect("NEGO");
        tls.write_all(
            &TsRequest {
                version: 6,
                nego: Some(challenge_message(&info, SERVER_CHALLENGE)),
                ..TsRequest::default()
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
        let _ = credssp::read_message(&mut tls).expect("AUTHENTICATE");
        // Half a DER header, then close: the client must report, not panic.
        tls.write_all(&[0x30]).unwrap();
        let _ = tls.flush();
    });
    let result = credssp_loopback(
        port,
        profile.path(),
        &Identity {
            user: USER.to_owned(),
            domain: DOMAIN.to_owned(),
            protocol: Protocol::Ntlm,
        },
        || PASSWORD.to_owned(),
    );
    peer.join().expect("fixture thread panicked");
    match result {
        Err(Error::Credssp(CredsspError::Transport(_))) | Err(Error::Io(_)) => {}
        other => panic!("expected a transport failure, got {other:?}"),
    }
}

/// A refusal code is carried to the caller unchanged and classified without
/// guessing: the account-locked code must not be reported as a wrong password.
#[test]
fn a_locked_account_keeps_its_own_cause_and_reads_the_password_once() {
    let endpoint = Endpoint::new();
    let profile = Profile::new();
    let (result, peer, calls) = run_with(
        &profile,
        &endpoint,
        "Not-The-Password",
        &endpoint.leaf,
        0xc000_0234,
    );
    match result {
        Err(Error::Credssp(CredsspError::ServerRejected(code))) => {
            assert_eq!(code, 0xc000_0234);
            let failure = LogonFailure::classify(code);
            assert_eq!(failure, LogonFailure::AccountLocked);
            assert_eq!(failure.slug(), "account-locked");
            assert!(!failure.infrastructure());
            assert!(
                !failure.text().contains("password"),
                "a lockout is not a wrong password: {}",
                failure.text()
            );
        }
        other => panic!("expected a lockout rejection, got {other:?}"),
    }
    assert_eq!(calls, 1, "the client must not retry with a second password");
    assert!(matches!(peer, PeerOutcome::Rejected));
}

/// An unmapped server code reaches the caller as itself and is described only as
/// unmapped: no invented cause, and no second logon attempt.
#[test]
fn an_unmapped_refusal_is_reported_as_unmapped_and_not_as_a_wrong_password() {
    let endpoint = Endpoint::new();
    let profile = Profile::new();
    let (result, peer, calls) = run_with(
        &profile,
        &endpoint,
        "Not-The-Password",
        &endpoint.leaf,
        0xc001_2345,
    );
    match result {
        Err(err @ Error::Credssp(CredsspError::ServerRejected(code))) => {
            assert_eq!(code, 0xc001_2345);
            let failure = LogonFailure::classify(code);
            assert_eq!(failure, LogonFailure::Unrecognised(code));
            assert_eq!(failure.unmapped(), Some(code));
            assert!(
                !failure.text().contains("password"),
                "an unknown code must not be called a wrong password: {}",
                failure.text()
            );
            let shown = err.to_string();
            assert!(
                shown.contains("0xc0012345"),
                "the code must stay visible: {shown}"
            );
        }
        other => panic!("expected an unmapped rejection, got {other:?}"),
    }
    assert_eq!(calls, 1);
    assert!(matches!(peer, PeerOutcome::Rejected));
}

/// Asking for Kerberos must fail before the profile is read, before the socket
/// is touched and before the password source runs: no silent NTLM downgrade.
#[test]
fn a_kerberos_request_is_refused_before_the_socket_and_the_password() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    // Port 1 has no listener on this machine and the profile does not exist, so
    // any attempt to connect or to read the pin would produce a different error.
    let result = credssp_loopback(
        1,
        Path::new("E:/portico-test-missing-profile"),
        &Identity {
            user: USER.to_owned(),
            domain: DOMAIN.to_owned(),
            protocol: Protocol::Kerberos,
        },
        move || {
            counter.fetch_add(1, Ordering::SeqCst);
            panic!("the password source must not run for a refused protocol");
        },
    );
    match result {
        Err(Error::Credssp(CredsspError::UnsupportedProtocol(protocol))) => {
            assert_eq!(protocol, Protocol::Kerberos);
            assert_eq!(protocol.label(), "kerberos");
        }
        other => panic!("expected an explicit protocol refusal, got {other:?}"),
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the password source ran for an unimplemented protocol"
    );
}
