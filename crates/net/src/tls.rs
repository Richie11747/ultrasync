//! TLS 1.3 with self-signed certificates. There is no certificate authority:
//! a peer is trusted because its exact certificate was pinned during pairing.
use anyhow::{Context, Result};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{ring, verify_tls13_signature, CryptoProvider},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, SignatureScheme,
};
use std::sync::Arc;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use usync_core::{Fingerprint, Home, Identity};

#[derive(Clone, Debug)]
pub enum Trust {
    /// Exactly this device.
    Only(Fingerprint),
    /// Any device in the peers file, re-read on each handshake so that
    /// unpairing takes effect without restarting the agent.
    Paired(Home),
    /// Anyone. Only for pairing, where the user compares the codes instead.
    AnyoneForPairing,
}

#[derive(Debug)]
struct Verifier {
    trust: Trust,
    provider: Arc<CryptoProvider>,
}

impl Verifier {
    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), Error> {
        let got = Fingerprint::of(cert);
        let trusted = match &self.trust {
            Trust::Only(want) => got == *want,
            Trust::Paired(home) => home
                .peers()
                .map_err(|e| Error::General(e.to_string()))?
                .iter()
                .any(|p| p.fingerprint == got),
            Trust::AnyoneForPairing => true,
        };
        if trusted {
            Ok(())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

fn no_tls12() -> Error {
    Error::General("TLS 1.2 is not supported".into())
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(cert).map(|()| ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(no_tls12())
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signature(m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for Verifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(cert).map(|()| ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(no_tls12())
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signature(m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

// rustls marks ring as deprecated only because it lacks post-quantum key
// exchange. Traffic stays on the local network, and ring builds without CMake.
#[allow(deprecated)]
fn verifier(trust: Trust) -> Arc<Verifier> {
    Arc::new(Verifier { trust, provider: Arc::new(ring::default_provider()) })
}

pub fn acceptor(id: &Identity, trust: Trust) -> Result<TlsAcceptor> {
    let v = verifier(trust);
    let mut config = rustls::ServerConfig::builder_with_provider(v.provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(v)
        .with_single_cert(
            vec![id.cert_der.clone().into()],
            PrivatePkcs8KeyDer::from(id.key_der.clone()).into(),
        )?;
    // A resumed session skips the certificate check, so a device could keep
    // connecting after it was unpaired. Never resume.
    config.send_tls13_tickets = 0;
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    Ok(TlsAcceptor::from(Arc::new(config)))
}

pub fn connector(id: &Identity, trust: Trust) -> Result<TlsConnector> {
    let v = verifier(trust);
    let mut config = rustls::ClientConfig::builder_with_provider(v.provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(v)
        .with_client_auth_cert(
            vec![id.cert_der.clone().into()],
            PrivatePkcs8KeyDer::from(id.key_der.clone()).into(),
        )?;
    config.resumption = rustls::client::Resumption::disabled();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// Unused by the verifier, but TLS requires a name.
pub fn server_name() -> ServerName<'static> {
    ServerName::try_from("usync").expect("valid name")
}

pub fn peer_fingerprint(conn: &rustls::CommonState) -> Result<Fingerprint> {
    let certs = conn.peer_certificates().context("peer sent no certificate")?;
    Ok(Fingerprint::of(certs.first().context("peer sent no certificate")?))
}
