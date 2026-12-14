use super::{CONFIRM_SIZE, Error, NlaMode, connect_loopback, negotiate_with_confirm};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{Resumption, WebPkiServerVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore,
    SignatureScheme, StreamOwned, version,
};
use std::fs::File;
use std::io::{self, Read};
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;

const MAX_PIN_BYTES: u64 = 64 * 1024;
const SERVER_NAME: &str = "localhost";

/// Live RDP transport after TLS verification, but before any RDP authentication.
/// Its transport is not exposed by this credential-free stage.
pub struct VerifiedTls {
    mode: NlaMode,
    pub(crate) _stream: StreamOwned<ClientConnection, TcpStream>,
    pub(crate) _confirm: [u8; CONFIRM_SIZE],
}

impl VerifiedTls {
    pub fn mode(&self) -> NlaMode {
        self.mode
    }
}

/// Negotiate NLA and complete TLS on one IPv4 loopback connection before calling
/// `after_verified`. Trust only the pre-provisioned `profile/server-cert.der`.
/// The exact self-signed leaf must be valid for `localhost`.
pub fn with_verified_loopback_tls<T>(
    port: u16,
    profile: &Path,
    after_verified: impl FnOnce(&mut VerifiedTls) -> T,
) -> Result<T, Error> {
    if port == 0 {
        return Err(Error::InvalidPort);
    }
    let config = pinned_config(read_pin(profile)?)?;
    let mut socket = connect_loopback(port)?;
    let (mode, confirm) = negotiate_with_confirm(&mut socket)?;
    let name = ServerName::try_from(SERVER_NAME).expect("fixed valid DNS name");
    let mut conn = ClientConnection::new(Arc::new(config), name).map_err(Error::Tls)?;
    conn.complete_io(&mut socket).map_err(handshake_error)?;
    if conn.is_handshaking() || conn.wants_write() {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    let mut session = VerifiedTls {
        mode,
        _stream: StreamOwned::new(conn, socket),
        _confirm: confirm,
    };
    Ok(after_verified(&mut session))
}

pub(super) fn read_pin(profile: &Path) -> Result<CertificateDer<'static>, Error> {
    let file = File::open(profile.join("server-cert.der")).map_err(Error::PinIo)?;
    if !file.metadata().map_err(Error::PinIo)?.is_file() {
        return Err(Error::InvalidPin);
    }
    read_bounded_pin(file)
}

fn read_bounded_pin(source: impl Read) -> Result<CertificateDer<'static>, Error> {
    let mut bytes = Vec::new();
    source
        .take(MAX_PIN_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(Error::PinIo)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_PIN_BYTES {
        return Err(Error::InvalidPin);
    }
    let pin = CertificateDer::from(bytes);
    // Parse as an end entity, not just as trust-anchor metadata. This rejects
    // non-certificate DER and trailing data before opening a network connection.
    rustls::server::ParsedCertificate::try_from(&pin).map_err(|_| Error::InvalidPin)?;
    Ok(pin)
}

fn pinned_config(pin: CertificateDer<'static>) -> Result<ClientConfig, Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = RootCertStore::empty();
    roots.add(pin.clone()).map_err(|_| Error::InvalidPin)?;
    let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .expect("a trust anchor was just added, no CRLs");
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&version::TLS13, &version::TLS12])
        .map_err(Error::Tls)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier { pin, webpki }))
        .with_no_client_auth();
    config.enable_early_data = false;
    config.resumption = Resumption::disabled();
    Ok(config)
}

#[derive(Debug)]
struct PinnedVerifier {
    pin: CertificateDer<'static>,
    webpki: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() != self.pin.as_ref() {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        // With only the pinned leaf as anchor and no intermediates, WebPKI must
        // check the pinned leaf's signature against its own public key, as well
        // as checking validity, end-entity constraints and the DNS SAN.
        self.webpki
            .verify_server_cert(end_entity, &[], server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }
}

pub(super) fn handshake_error(err: io::Error) -> Error {
    match err
        .get_ref()
        .and_then(|e| e.downcast_ref::<rustls::Error>())
    {
        Some(
            e @ (rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented),
        ) => Error::CertificateRejected(e.clone()),
        Some(e) => Error::Tls(e.clone()),
        None => Error::Io(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_pin_is_one_bounded_der_certificate() {
        let cert = rcgen::generate_simple_self_signed(vec![SERVER_NAME.into()])
            .unwrap()
            .cert;
        let der = cert.der().as_ref();
        assert_eq!(read_bounded_pin(der).unwrap().as_ref(), der);

        let trailing = [der, &[0]].concat();
        let two = [der, der].concat();
        for invalid in [&[][..], b"not DER", &trailing, &two] {
            assert!(matches!(read_bounded_pin(invalid), Err(Error::InvalidPin)));
        }

        let mut oversized = io::repeat(0);
        let mut counter = (&mut oversized).take(MAX_PIN_BYTES + 2);
        assert!(matches!(
            read_bounded_pin(&mut counter),
            Err(Error::InvalidPin)
        ));
        assert_eq!(counter.limit(), 1);
    }

    #[test]
    fn exact_pin_does_not_override_validity_or_self_signature() {
        let cert = rcgen::generate_simple_self_signed(vec![SERVER_NAME.into()])
            .unwrap()
            .cert;
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        let verify = |der: CertificateDer<'static>, now| {
            let mut roots = RootCertStore::empty();
            roots.add(der.clone()).unwrap();
            let webpki = WebPkiServerVerifier::builder_with_provider(
                Arc::new(roots),
                Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
            )
            .build()
            .unwrap();
            let verifier = PinnedVerifier {
                pin: der.clone(),
                webpki,
            };
            verifier.verify_server_cert(&der, &[], &name, &[], now)
        };

        let now = UnixTime::now();
        assert!(verify(cert.der().clone(), now).is_ok());
        let epoch = UnixTime::since_unix_epoch(std::time::Duration::ZERO);
        assert!(matches!(
            verify(cert.der().clone(), epoch),
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. }
            ))
        ));

        let mut der = cert.der().to_vec();
        *der.last_mut().unwrap() ^= 1; // Change the signature without altering the DER shape.
        assert!(matches!(
            verify(CertificateDer::from(der), now),
            Err(rustls::Error::InvalidCertificate(
                CertificateError::BadSignature
            ))
        ));
    }
}
