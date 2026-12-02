//! Direct loopback endpoints for the credential-free, verified TLS gate.
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use portico_rdp::{Error, NlaMode, with_verified_loopback_tls};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{AlertDescription, ServerConfig, ServerConnection};

const REQUEST: [u8; 19] = [
    3, 0, 0, 19, 14, 0xe0, 0, 0, 0, 0, 0, 1, 0, 8, 0, 11, 0, 0, 0,
];
const HYBRID_CONFIRM: [u8; 19] = [3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0];
const TIMEOUT: Duration = Duration::from_secs(5);
const PIN_FILE: &str = "server-cert.der";

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "portico-rdp-tls-{}-{}",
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
    fn new(dns_name: &str) -> Self {
        let signing_key = rcgen::KeyPair::generate().expect("generate test key");
        Self::with_key(dns_name, &signing_key, 1)
    }

    fn with_key(dns_name: &str, signing_key: &rcgen::KeyPair, serial: u64) -> Self {
        let mut params = rcgen::CertificateParams::new(vec![dns_name.to_owned()]).unwrap();
        params.serial_number = Some(serial.into());
        let leaf = params.self_signed(signing_key).unwrap().der().clone();
        let key = PrivatePkcs8KeyDer::from(signing_key.serialize_der());
        let mut config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("configure fixture TLS versions")
                .with_no_client_auth()
                .with_single_cert(vec![leaf.clone()], key.into())
                .expect("configure fixture leaf and key");
        // Every connection must present the leaf. Do not send post-handshake tickets.
        config.send_tls13_tickets = 0;
        config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        Self {
            leaf,
            config: Arc::new(config),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PeerEnd {
    Eof,
    FatalAlert(AlertDescription),
}

#[derive(Debug)]
struct PeerObservation {
    handshake_completed: bool,
    application_bytes: usize,
    end: PeerEnd,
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

fn serve(listener: TcpListener, config: Arc<ServerConfig>) -> PeerObservation {
    serve_request(listener, config, &REQUEST)
}
fn serve_request(
    listener: TcpListener,
    config: Arc<ServerConfig>,
    expected: &[u8; 19],
) -> PeerObservation {
    let mut socket = accept(&listener);
    let mut request = [0; REQUEST.len()];
    socket.read_exact(&mut request).expect("read X.224 request");
    assert_eq!(&request, expected);
    socket
        .write_all(&HYBRID_CONFIRM)
        .expect("send HYBRID confirm");

    let mut tls = ServerConnection::new(config).expect("create fixture TLS state");
    let mut application_bytes = 0;
    let end = loop {
        while tls.wants_write() {
            tls.write_tls(&mut socket)
                .expect("send fixture TLS records");
        }
        if tls.read_tls(&mut socket).expect("read fixture TLS records") == 0 {
            break PeerEnd::Eof;
        }
        let result = tls.process_new_packets();
        // Count and discard already decrypted plaintext, without copying or retaining it.
        let mut reader = tls.reader();
        loop {
            match reader.fill_buf() {
                Ok([]) => break,
                Ok(chunk) => {
                    let len = chunk.len();
                    application_bytes += len;
                    reader.consume(len);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("read fixture TLS plaintext: {err}"),
            }
        }
        match result {
            Ok(_) => {}
            Err(rustls::Error::AlertReceived(alert)) => break PeerEnd::FatalAlert(alert),
            Err(err) => panic!("fixture TLS protocol failure: {err}"),
        }
    };
    PeerObservation {
        handshake_completed: !tls.is_handshaking(),
        application_bytes,
        end,
    }
}

#[derive(Default)]
struct TestSecretSource {
    requests: usize,
}

impl TestSecretSource {
    fn request(&mut self) {
        // Spy only: there is no password value or authentication protocol in this test.
        self.requests += 1;
    }
}

fn exchange(
    listener: &TcpListener,
    profile: &Profile,
    endpoint: &Endpoint,
    source: &mut TestSecretSource,
) -> (Result<NlaMode, Error>, PeerObservation) {
    let port = listener.local_addr().unwrap().port();
    let listener = listener.try_clone().unwrap();
    let config = Arc::clone(&endpoint.config);
    let peer = thread::spawn(move || serve(listener, config));
    let result = with_verified_loopback_tls(port, profile.path(), |verified| {
        source.request();
        verified.mode()
    });
    (result, peer.join().expect("fixture thread failed"))
}

fn assert_certificate_rejected(
    result: Result<NlaMode, Error>,
    peer: PeerObservation,
) -> rustls::CertificateError {
    let certificate_error = match result {
        Err(Error::CertificateRejected(rustls::Error::InvalidCertificate(error))) => error,
        other => panic!("expected a TLS certificate verification error, got {other:?}"),
    };
    assert!(!peer.handshake_completed, "fixture completed TLS handshake");
    assert_eq!(
        peer.end,
        PeerEnd::FatalAlert(AlertDescription::from(certificate_error.clone())),
        "expected the corresponding TLS alert from the client"
    );
    assert_eq!(
        peer.application_bytes, 0,
        "fixture received application data"
    );
    certificate_error
}

#[test]
fn changed_leaf_is_rejected_before_secret_request_or_application_data() {
    let a = Endpoint::new("localhost");
    let b = Endpoint::new("localhost");
    assert!(a.leaf != b.leaf, "fixtures must have distinct certificates");
    let profile = Profile::new();
    fs::write(profile.pin_path(), a.leaf.as_ref()).unwrap();
    let listener = listen();

    let mut controls = TestSecretSource::default();
    for expected_requests in 1..=2 {
        let (result, peer) = exchange(&listener, &profile, &a, &mut controls);
        assert_eq!(
            result.expect("accept exact pinned localhost leaf"),
            NlaMode::Hybrid
        );
        assert!(peer.handshake_completed, "control did not complete TLS");
        assert_eq!(peer.end, PeerEnd::Eof);
        assert_eq!(controls.requests, expected_requests);
    }

    let mut forbidden = TestSecretSource::default();
    // New socket and TLS state, same loopback port and unchanged profile.
    let (result, peer) = exchange(&listener, &profile, &b, &mut forbidden);
    let error = assert_certificate_rejected(result, peer);
    assert_eq!(
        error,
        rustls::CertificateError::ApplicationVerificationFailure
    );
    assert_eq!(forbidden.requests, 0);
    assert!(
        fs::read(profile.pin_path()).unwrap() == a.leaf.as_ref(),
        "the pinned profile was modified"
    );
}

#[test]
fn reissued_leaf_with_the_same_key_requires_a_new_pin() {
    let key = rcgen::KeyPair::generate().unwrap();
    let a = Endpoint::with_key("localhost", &key, 1);
    let b = Endpoint::with_key("localhost", &key, 2);
    assert_ne!(a.leaf, b.leaf);
    let old = Profile::new();
    let new = Profile::new();
    fs::write(old.pin_path(), a.leaf.as_ref()).unwrap();
    fs::write(new.pin_path(), b.leaf.as_ref()).unwrap();
    let listener = listen();
    let mut source = TestSecretSource::default();

    let (result, peer) = exchange(&listener, &old, &b, &mut source);
    assert_eq!(
        assert_certificate_rejected(result, peer),
        rustls::CertificateError::ApplicationVerificationFailure
    );
    assert_eq!(source.requests, 0);
    let (result, peer) = exchange(&listener, &new, &b, &mut source);
    assert_eq!(result.unwrap(), NlaMode::Hybrid);
    assert!(peer.handshake_completed);
    assert_eq!(source.requests, 1);
}

#[test]
fn peer_byte_counter_detects_non_secret_application_data() {
    // Calibrate the observation independently: only this test client sends a public marker.
    const MARKER: &[u8] = b"fixture-ok";
    let endpoint = Endpoint::new("localhost");
    let listener = listen();
    let addr = listener.local_addr().unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(endpoint.leaf).unwrap();
    let peer = thread::spawn(move || serve(listener, endpoint.config));
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let mut socket = TcpStream::connect_timeout(&addr, TIMEOUT).unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    socket.set_write_timeout(Some(TIMEOUT)).unwrap();
    socket.write_all(&REQUEST).unwrap();
    let mut confirm = [0; HYBRID_CONFIRM.len()];
    socket.read_exact(&mut confirm).unwrap();
    assert_eq!(confirm, HYBRID_CONFIRM);
    let mut conn =
        rustls::ClientConnection::new(Arc::new(config), "localhost".try_into().unwrap()).unwrap();
    conn.complete_io(&mut socket).unwrap();
    let mut stream = rustls::StreamOwned::new(conn, socket);
    stream.write_all(MARKER).unwrap();
    stream.flush().unwrap();
    drop(stream);
    let observed = peer.join().unwrap();
    assert!(observed.handshake_completed);
    assert_eq!(observed.application_bytes, MARKER.len());
}

#[test]
fn exact_pin_does_not_override_localhost_identity() {
    let wrong = Endpoint::new("wrong.test");
    let profile = Profile::new();
    fs::write(profile.pin_path(), wrong.leaf.as_ref()).unwrap();
    let mut source = TestSecretSource::default();
    let (result, peer) = exchange(&listen(), &profile, &wrong, &mut source);
    assert!(matches!(
        assert_certificate_rejected(result, peer),
        rustls::CertificateError::NotValidForName
            | rustls::CertificateError::NotValidForNameContext { .. }
    ));
    assert_eq!(source.requests, 0);
}

#[test]
fn missing_or_malformed_pin_is_rejected_before_connect() {
    let profile = Profile::new();
    // Use a live listener so a network error cannot stand in for local rejection.
    let listener = listen();
    let port = listener.local_addr().unwrap().port();
    let mut source = TestSecretSource::default();
    for malformed in [false, true] {
        if malformed {
            fs::write(profile.pin_path(), b"not an X.509 DER certificate").unwrap();
        }
        let result = with_verified_loopback_tls(port, profile.path(), |_| source.request());
        match (malformed, result) {
            (false, Err(Error::PinIo(err))) if err.kind() == io::ErrorKind::NotFound => {}
            (true, Err(Error::InvalidPin)) => {}
            (_, other) => {
                panic!("expected a local pin error (malformed={malformed}), got {other:?}")
            }
        }
        assert!(
            matches!(listener.accept(), Err(err) if err.kind() == io::ErrorKind::WouldBlock),
            "gate connected before rejecting pin (malformed={malformed})"
        );
        assert_eq!(source.requests, 0);
    }
}

#[cfg(feature = "desktop-session")]
#[test]
fn desktop_handshake_rejects_a_same_key_renewal_before_secret_or_app_bytes() {
    use ring::digest::{SHA256, digest};
    let key = rcgen::KeyPair::generate().unwrap();
    let a = Endpoint::with_key("localhost", &key, 9);
    let b = Endpoint::with_key("localhost", &key, 10);
    let pin = |cert: &CertificateDer<'_>| {
        format!(
            "SHA256:{}",
            digest(&SHA256, cert.as_ref())
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        )
    };
    assert_ne!(pin(&a.leaf), pin(&b.leaf));
    let expected = pin(&a.leaf);
    let listener = listen();
    let addr = listener.local_addr().unwrap();
    let mut hybrid = REQUEST;
    hybrid[15] = 3;
    let server = thread::spawn(move || serve_request(listener, b.config, &hybrid));
    let mut source = TestSecretSource::default();
    let result = portico_rdp::peer::inspect(
        TcpStream::connect_timeout(&addr, TIMEOUT).unwrap(),
        "localhost".into(),
        Some(expected.clone()),
    )
    .and_then(|c| c.approve(&expected))
    .map(|_| source.request());
    assert!(matches!(
        result,
        Err(Error::CertificateRejected(
            rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure
            )
        ))
    ));
    assert_eq!(source.requests, 0);
    let seen = server.join().unwrap();
    assert!(!seen.handshake_completed);
    assert_eq!(seen.application_bytes, 0);
    assert!(matches!(seen.end, PeerEnd::FatalAlert(_)));
}
