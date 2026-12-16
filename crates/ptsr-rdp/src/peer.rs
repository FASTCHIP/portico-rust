//! A completed TLS handshake is not yet a trusted desktop. A candidate has no I/O or login method.
use crate::{CONFIRM_SIZE, Error, NlaMode, negotiate_request};
use ironrdp_pdu::nego::SecurityProtocol;
use rustls::client::{
    Resumption, WebPkiServerVerifier,
    danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore,
    SignatureScheme, StreamOwned,
};
use std::{fmt::Write as _, net::TcpStream, sync::Arc, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertIssue {
    Name,
    Expired,
    NotYetValid,
    Changed,
    Other,
}
impl CertIssue {
    pub fn classify(err: &rustls::Error) -> Self {
        use rustls::CertificateError as C;
        match err {
            rustls::Error::InvalidCertificate(
                C::NotValidForName | C::NotValidForNameContext { .. },
            ) => Self::Name,
            rustls::Error::InvalidCertificate(C::Expired | C::ExpiredContext { .. }) => {
                Self::Expired
            }
            rustls::Error::InvalidCertificate(C::NotValidYet | C::NotValidYetContext { .. }) => {
                Self::NotYetValid
            }
            rustls::Error::InvalidCertificate(C::ApplicationVerificationFailure) => Self::Changed,
            _ => Self::Other,
        }
    }
}
pub struct Candidate {
    mismatch: bool,
    socket: Trusted,
    fingerprint: String,
}
pub struct Trusted {
    pub(super) wire: StreamOwned<ClientConnection, TcpStream>,
    pub(super) confirm: [u8; CONFIRM_SIZE],
    pub(super) host: String,
    pub(super) public_key: Vec<u8>,
}
impl Candidate {
    pub fn name_mismatch(&self) -> bool {
        self.mismatch
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    /// The decision must identify this exact handshake. No connection is reopened.
    pub fn approve(self, accepted: &str) -> Result<Trusted, Error> {
        if accepted != self.fingerprint {
            return Err(Error::InvalidPin);
        }
        Ok(self.socket)
    }
}
fn fingerprint(der: &[u8]) -> String {
    let mut fp = String::from("SHA256:");
    for b in ring::digest::digest(&ring::digest::SHA256, der).as_ref() {
        write!(fp, "{b:02x}").expect("string write");
    }
    fp
}
#[derive(Debug)]
struct Identity {
    ip_warning: bool,
    mismatch: Arc<std::sync::atomic::AtomicBool>,
    known: Option<String>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}
impl ServerCertVerifier for Identity {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end.is_empty()
            || end.len() > 65536
            || chain.len() > 8
            || chain.iter().any(|d| d.len() > 65536)
        {
            return Err(CertificateError::BadEncoding.into());
        }
        if self
            .known
            .as_ref()
            .is_some_and(|pin| pin != &fingerprint(end.as_ref()))
        {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        // The issuer path checks validity, usages, signatures and SAN; it does not grant trust.
        // The AUTHORIZATION is the user's independent full-leaf pin. No OS trust is changed.
        let (anchor, rest) = chain.split_last().unwrap_or((end, &[]));
        let mut roots = RootCertStore::empty();
        roots
            .add(anchor.clone())
            .map_err(|_| CertificateError::BadEncoding)?;
        let v = WebPkiServerVerifier::builder_with_provider(roots.into(), self.provider.clone())
            .build()
            .map_err(|_| CertificateError::BadEncoding)?;
        match v.verify_server_cert(end, rest, name, ocsp, now) {
            Err(ref err)
                if self.ip_warning
                    && matches!(name, ServerName::IpAddress(_))
                    && CertIssue::classify(err) == CertIssue::Name =>
            {
                // WebPKI checked validity, signatures and usage before the subject-name check.
                // Only expose a Candidate: CredSSP still requires endpoint-bound fingerprint approval.
                self.mismatch
                    .store(true, std::sync::atomic::Ordering::Release);
                Ok(ServerCertVerified::assertion())
            }
            result => result,
        }
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            m,
            c,
            d,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            m,
            c,
            d,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
/// A live socket, privately dialed for `host`. Only HYBRID is accepted by the Windows preview.
pub fn inspect(socket: TcpStream, host: String, known: Option<String>) -> Result<Candidate, Error> {
    inspect_with_ip_warning(socket, host, known, false)
}
pub fn inspect_with_ip_warning(
    mut socket: TcpStream,
    host: String,
    known: Option<String>,
    ip_warning: bool,
) -> Result<Candidate, Error> {
    let mismatch = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let name = ServerName::try_from(host.clone()).map_err(|_| Error::InvalidPin)?;
    socket.set_read_timeout(Some(Duration::from_secs(8)))?;
    socket.set_write_timeout(Some(Duration::from_secs(8)))?;
    let (mode, confirm) = negotiate_request(
        &mut socket,
        SecurityProtocol::SSL | SecurityProtocol::HYBRID,
    )?;
    if mode != NlaMode::Hybrid {
        return Err(Error::NlaRequired);
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(Error::Tls)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Identity {
            known,
            provider,
            ip_warning,
            mismatch: mismatch.clone(),
        }))
        .with_no_client_auth();
    cfg.enable_early_data = false;
    cfg.resumption = Resumption::disabled();
    let mut conn = ClientConnection::new(Arc::new(cfg), name).map_err(Error::Tls)?;
    conn.complete_io(&mut socket)
        .map_err(crate::tls::handshake_error)?;
    if conn.is_handshaking() || conn.wants_write() {
        return Err(Error::InvalidFrame);
    }
    let der = conn
        .peer_certificates()
        .and_then(|c| c.first())
        .ok_or(Error::InvalidPin)?;
    let fp = fingerprint(der.as_ref());
    let cert: picky_asn1_x509::Certificate =
        picky_asn1_der::from_bytes(der.as_ref()).map_err(|_| Error::InvalidPin)?;
    let picky_asn1_x509::PublicKey::Rsa(key) = cert
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
    else {
        return Err(Error::UnsupportedKey);
    };
    let public_key = picky_asn1_der::to_vec(&key.0).map_err(|_| Error::InvalidPin)?;
    Ok(Candidate {
        mismatch: mismatch.load(std::sync::atomic::Ordering::Acquire),
        fingerprint: fp,
        socket: Trusted {
            wire: StreamOwned::new(conn, socket),
            confirm,
            host,
            public_key,
        },
    })
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    #[test]
    fn pin_is_not_a_waiver_for_dns_validity_or_leaf_signature() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
            .unwrap()
            .cert;
        let check = |bytes: CertificateDer<'static>, host: &str, at| {
            let identity = Identity {
                ip_warning: false,
                mismatch: Default::default(),
                known: Some(fingerprint(bytes.as_ref())),
                provider: Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
            };
            identity.verify_server_cert(
                &bytes,
                &[],
                &ServerName::try_from(host.to_owned()).unwrap(),
                &[],
                at,
            )
        };
        assert!(check(cert.der().clone(), "localhost", UnixTime::now()).is_ok());
        for name in ["wrong.invalid", "127.0.0.1"] {
            assert_eq!(
                CertIssue::classify(&check(cert.der().clone(), name, UnixTime::now()).unwrap_err()),
                CertIssue::Name
            );
        }
        assert_eq!(
            CertIssue::classify(
                &check(
                    cert.der().clone(),
                    "localhost",
                    UnixTime::since_unix_epoch(Duration::ZERO)
                )
                .unwrap_err()
            ),
            CertIssue::NotYetValid
        );
        assert!(
            check(
                cert.der().clone(),
                "localhost",
                UnixTime::since_unix_epoch(Duration::ZERO)
            )
            .is_err()
        );
        let mut bad = cert.der().to_vec();
        *bad.last_mut().unwrap() ^= 1;
        assert!(check(bad.into(), "localhost", UnixTime::now()).is_err());
    }
}
