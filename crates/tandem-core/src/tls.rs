//! TLS for KDE Connect: mutual TLS with self-signed certificates.
//!
//! Certificate *chains* are never validated. Trust comes from pinning the
//! peer certificate at pairing time (TOFU), which is checked by the caller
//! after the handshake. Handshake signatures are still verified properly.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme,
};
use sha2::{Digest, Sha256};

use crate::identity::Identity;

#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Debug)]
struct AcceptAny(Arc<CryptoProvider>);

impl AcceptAny {
    fn tls12(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn tls13(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls12(m, c, d)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls13(m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for AcceptAny {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }
    fn client_auth_mandatory(&self) -> bool {
        true
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls12(m, c, d)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.tls13(m, c, d)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

fn key(identity: &Identity) -> PrivateKeyDer<'static> {
    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()))
}

fn cert(identity: &Identity) -> Vec<CertificateDer<'static>> {
    vec![CertificateDer::from(identity.cert_der.clone())]
}

/// Config for when we play the TLS *server* role (we opened the TCP connection).
pub fn server_config(identity: &Identity) -> anyhow::Result<Arc<ServerConfig>> {
    let p = provider();
    let cfg = ServerConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(AcceptAny(p)))
        .with_single_cert(cert(identity), key(identity))?;
    Ok(Arc::new(cfg))
}

/// Config for when we play the TLS *client* role (we accepted the TCP connection,
/// or we are downloading a payload).
pub fn client_config(identity: &Identity) -> anyhow::Result<Arc<ClientConfig>> {
    let p = provider();
    let cfg = ClientConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny(p)))
        .with_client_auth_cert(cert(identity), key(identity))?;
    Ok(Arc::new(cfg))
}

pub fn cert_common_name(der: &[u8]) -> anyhow::Result<String> {
    let (_, cert) = x509_parser::parse_x509_certificate(der)?;
    let cn = cert
        .subject()
        .iter_common_name()
        .next()
        .ok_or_else(|| anyhow::anyhow!("certificate has no CN"))?
        .as_str()?
        .to_string();
    Ok(cn)
}

/// DER-encoded SubjectPublicKeyInfo, which is what Qt's `publicKey().toDer()` returns.
pub fn cert_spki(der: &[u8]) -> anyhow::Result<Vec<u8>> {
    let (_, cert) = x509_parser::parse_x509_certificate(der)?;
    Ok(cert.tbs_certificate.subject_pki.raw.to_vec())
}

/// The 8-character code both devices show while pairing.
pub fn verification_key(
    our_cert: &[u8],
    their_cert: &[u8],
    timestamp: i64,
) -> anyhow::Result<String> {
    let mut a = cert_spki(our_cert)?;
    let mut b = cert_spki(their_cert)?;
    if a < b {
        std::mem::swap(&mut a, &mut b);
    }
    let mut h = Sha256::new();
    h.update(&a);
    h.update(&b);
    h.update(timestamp.to_string().as_bytes());
    Ok(hex::encode(h.finalize())[..8].to_uppercase())
}

/// SHA-256 fingerprint of a certificate, for display.
pub fn fingerprint(der: &[u8]) -> String {
    hex::encode(Sha256::digest(der))
        .as_bytes()
        .chunks(2)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_key_is_symmetric() {
        let a = Identity::ephemeral("a", "phone").unwrap();
        let b = Identity::ephemeral("b", "laptop").unwrap();
        let k1 = verification_key(&a.cert_der, &b.cert_der, 1_700_000_000).unwrap();
        let k2 = verification_key(&b.cert_der, &a.cert_der, 1_700_000_000).unwrap();
        assert_eq!(k1, k2);
        assert_eq!(k1.len(), 8);
        assert_ne!(k1, verification_key(&a.cert_der, &b.cert_der, 1).unwrap());
    }

    #[test]
    fn configs_build() {
        let a = Identity::ephemeral("a", "phone").unwrap();
        server_config(&a).unwrap();
        client_config(&a).unwrap();
    }
}
