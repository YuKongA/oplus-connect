//! TLS helpers for OPPO Share file transfers:
//! - Fresh self-signed P-256 X.509 v3 server certificate generated via `aws-lc-rs`
//!   (used by our PC → phone file server on TCP 46890).
//! - Mutual-TLS client connector using the phone's `clientCert`/`clientPriKey`
//!   from `init.connected` with per-transfer SHA-256 server-cert pinning
//!   (`PhonePinVerifier`), because the phone's share server uses a throwaway
//!   self-signed `CN=localhost` certificate whose CA only signs client certs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use sha2::Digest;
use tracing::warn;

#[derive(Clone, Debug)]
pub struct OshareIdentity {
    pub ip: String,
    pub port: u16,
    pub ca_pem: String,
    pub cert_pem: String,
    pub key_pem: String,
}

/// SHA-256 fingerprints of the first certificate presented by each active phone
/// share server `(ip, port)`. Cleared when the transfer session ends.
type ServerPinMap = HashMap<(String, u16), [u8; 32]>;

static SERVER_PINS: Mutex<Option<ServerPinMap>> = Mutex::new(None);

pub fn clear_server_pin(ip: &str, port: u16) {
    if let Ok(mut guard) = SERVER_PINS.lock()
        && let Some(map) = guard.as_mut()
    {
        map.remove(&(ip.to_string(), port));
    }
}

#[derive(Debug)]
struct PhonePinVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
    pin_key: (String, u16),
}

impl PhonePinVerifier {
    fn new(ip: &str, port: u16, provider: Arc<rustls::crypto::CryptoProvider>) -> Self {
        Self {
            provider,
            pin_key: (ip.to_string(), port),
        }
    }
}

impl rustls::client::danger::ServerCertVerifier for PhonePinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let fp: [u8; 32] = sha2::Sha256::digest(end_entity.as_ref()).into();
        let mut guard = SERVER_PINS.lock().unwrap_or_else(|p| p.into_inner());
        let pins = guard.get_or_insert_with(HashMap::new);
        match pins.get(&self.pin_key) {
            Some(existing) if *existing != fp => {
                warn!(
                    "file_share: phone share server {}:{} changed certificate mid-session; refusing",
                    self.pin_key.0, self.pin_key.1
                );
                Err(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::ApplicationVerificationFailure,
                ))
            }
            Some(_) => Ok(rustls::client::danger::ServerCertVerified::assertion()),
            None => {
                pins.insert(self.pin_key.clone(), fp);
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Builds a mutual-TLS connector authenticating to the phone's share server
/// with the client cert/key received in `init.connected`.
pub fn build_client_connector(
    identity: &OshareIdentity,
    ip: &str,
    port: u16,
    alpn_http1: bool,
) -> Result<tokio_rustls::TlsConnector, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(identity.cert_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("invalid clientCert PEM: {e}"))?;
    let key = PrivateKeyDer::from_pem_slice(identity.key_pem.as_bytes())
        .map_err(|e| format!("invalid clientPriKey PEM: {e}"))?;
    let verifier = PhonePinVerifier::new(ip, port, provider.clone());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol config error: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_client_auth_cert(certs, key)
        .map_err(|e| format!("TLS client auth config error: {e}"))?;
    if alpn_http1 {
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    }
    Ok(tokio_rustls::TlsConnector::from(Arc::new(cfg)))
}

/// Generates a fresh self-signed P-256 ECDSA X.509 v3 certificate for `CN=localhost`
/// and returns a `tokio_rustls::TlsAcceptor` for the PC → phone file server.
pub fn build_server_acceptor() -> Result<tokio_rustls::TlsAcceptor, String> {
    let (cert_der, key_der) = generate_self_signed_localhost()?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS server config error: {e}"))?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], PrivateKeyDer::Pkcs8(key_der))
        .map_err(|e| format!("TLS server cert error: {e}"))?;
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(cfg)))
}

/// Pure-DER X.509 v3 self-signed certificate for `CN=localhost` signed by a
/// freshly generated P-256 ECDSA key pair (`aws-lc-rs`).
pub fn generate_self_signed_localhost()
-> Result<(CertificateDer<'static>, PrivatePkcs8KeyDer<'static>), String> {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| "P-256 key generation failed".to_string())?;
    let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref())
        .map_err(|_| "P-256 key parse failed".to_string())?;
    let pub_bytes = key_pair.public_key().as_ref();

    // Random positive 16-byte serial number (MSB cleared, high bit of byte 0 cleared -> positive).
    let mut serial = [0u8; 16];
    rng.fill(&mut serial)
        .map_err(|_| "serial random fill failed".to_string())?;
    serial[0] = (serial[0] & 0x7f) | 0x01;

    // AlgorithmIdentifier: ecdsa-with-SHA256 (1.2.840.10045.4.3.2)
    let sig_alg = der_seq(&[der_oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02])]);

    // Name: CN=localhost (OID 2.5.4.3)
    let cn_atv = der_seq(&[
        der_oid(&[0x55, 0x04, 0x03]),
        der_tlv(0x0c, b"localhost"), // UTF8String
    ]);
    let name = der_seq(&[der_tlv(0x31, &cn_atv)]); // SET { AttributeTypeAndValue }

    // Validity: 2024-01-01T00:00:00Z .. 2036-12-31T23:59:59Z (UTCTime)
    let validity = der_seq(&[
        der_tlv(0x17, b"240101000000Z"),
        der_tlv(0x17, b"361231235959Z"),
    ]);

    // SubjectPublicKeyInfo: id-ecPublicKey (1.2.840.10045.2.1) + prime256v1 (1.2.840.10045.3.1.7)
    let spki_alg = der_seq(&[
        der_oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]),
        der_oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]),
    ]);
    let spki = der_seq(&[spki_alg, der_bit_string(pub_bytes)]);

    // Extensions: BasicConstraints (CA:FALSE) + SAN (DNS:localhost)
    let ext_bc = der_seq(&[
        der_oid(&[0x55, 0x1d, 0x13]), // 2.5.29.19 basicConstraints
        der_tlv(0x04, &der_seq(&[])),
    ]);
    let san_value = der_seq(&[der_tlv(0x82, b"localhost")]); // dNSName [2]
    let ext_san = der_seq(&[
        der_oid(&[0x55, 0x1d, 0x11]), // 2.5.29.17 subjectAltName
        der_tlv(0x04, &san_value),
    ]);
    let extensions = der_tlv(0xa3, &der_seq(&[ext_bc, ext_san]));

    // TBSCertificate
    let version_v3 = der_tlv(0xa0, &der_tlv(0x02, &[0x02])); // [0] EXPLICIT INTEGER 2 (v3)
    let tbs = der_seq(&[
        version_v3,
        der_tlv(0x02, &serial),
        sig_alg.clone(),
        name.clone(),
        validity,
        name,
        spki,
        extensions,
    ]);

    let sig = key_pair
        .sign(&rng, &tbs)
        .map_err(|_| "certificate signing failed".to_string())?;
    let cert_der = der_seq(&[tbs, sig_alg, der_bit_string(sig.as_ref())]);

    Ok((
        CertificateDer::from(cert_der),
        PrivatePkcs8KeyDer::from(pkcs8.as_ref().to_vec()),
    ))
}

fn der_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() + 6);
    out.push(tag);
    let len = value.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x82);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x84);
        out.extend_from_slice(&(len as u32).to_be_bytes());
    }
    out.extend_from_slice(value);
    out
}

fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = parts.iter().map(Vec::len).sum();
    let mut body = Vec::with_capacity(total);
    for part in parts {
        body.extend_from_slice(part);
    }
    der_tlv(0x30, &body)
}

fn der_oid(encoded: &[u8]) -> Vec<u8> {
    der_tlv(0x06, encoded)
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(0x00); // 0 unused bits
    body.extend_from_slice(bytes);
    der_tlv(0x03, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn self_signed_cert_handshakes_and_pin_rejects_cert_swap() {
        let acceptor1 = build_server_acceptor().unwrap();
        let acceptor2 = build_server_acceptor().unwrap();

        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let pin_ip = "127.0.0.1";
        let pin_port = 59_123;
        clear_server_pin(pin_ip, pin_port);

        let make_client = || {
            let verifier = PhonePinVerifier::new(pin_ip, pin_port, provider.clone());
            let cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(verifier))
                .with_no_client_auth();
            tokio_rustls::TlsConnector::from(Arc::new(cfg))
        };

        // First handshake succeeds and pins acceptor1's cert.
        let (c_io, s_io) = tokio::io::duplex(64 * 1024);
        let s_task = tokio::spawn(async move {
            let mut tls = acceptor1.accept(s_io).await.unwrap();
            tls.write_all(b"ok").await.unwrap();
            tls.shutdown().await.unwrap();
        });
        let mut c_tls = make_client()
            .connect(ServerName::try_from("localhost").unwrap(), c_io)
            .await
            .unwrap();
        let mut buf = [0u8; 2];
        c_tls.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ok");
        s_task.await.unwrap();

        // Second handshake with a different cert on the same (ip, port) must fail!
        let (c_io2, s_io2) = tokio::io::duplex(64 * 1024);
        let s_task2 = tokio::spawn(async move {
            let _ = acceptor2.accept(s_io2).await;
        });
        let res = make_client()
            .connect(ServerName::try_from("localhost").unwrap(), c_io2)
            .await;
        assert!(res.is_err(), "pin verifier must reject swapped server cert");
        let _ = s_task2.await;
        clear_server_pin(pin_ip, pin_port);
    }
}
