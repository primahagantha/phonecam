//! TLS 1.3 self-signed ECDSA P-256 identity generation, SHA-256 pinning, and `rustls` config.
//!
//! Generates an RFC 5280 compliant X.509 v3 DER certificate + PKCS#8 DER private
//! key using `ring` (zero additional network/cert crates). Desktop exposes the
//! certificate's 64-char lowercase hex SHA-256 fingerprint (`tlsCertSha256`) in
//! QR pairing payloads, UDP discovery beacons, and handshake responses so
//! Android pins the exact server certificate on TCP port `48721`.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use phonecam_protocol::compare_constant_time;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as RustlsError, ServerConfig, SignatureScheme,
};
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    #[error("ECDSA key generation failed")]
    KeyGen,
    #[error("X.509 DER encoding failed")]
    Der,
    #[error("TLS configuration error: {0}")]
    Rustls(#[from] RustlsError),
    #[error("invalid SHA-256 fingerprint (expected 64 lowercase hex chars)")]
    InvalidFingerprint,
}

/// Persisted or ephemeral server TLS 1.3 identity (ECDSA P-256 self-signed X.509 DER).
#[derive(Clone)]
pub struct TlsIdentity {
    cert_der: Vec<u8>,
    key_pkcs8_der: Vec<u8>,
    cert_sha256: String,
}

impl std::fmt::Debug for TlsIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsIdentity")
            .field("cert_sha256", &self.cert_sha256)
            .field("cert_len", &self.cert_der.len())
            .finish_non_exhaustive()
    }
}

impl TlsIdentity {
    /// Generates a fresh ECDSA P-256 self-signed X.509 v3 DER certificate and PKCS#8 key.
    pub fn generate() -> Result<Self, TlsError> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .map_err(|_| TlsError::KeyGen)?;
        let key_pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                .map_err(|_| TlsError::KeyGen)?;

        let mut serial = [0u8; 16];
        rng.fill(&mut serial).map_err(|_| TlsError::KeyGen)?;
        // RFC 5280 §4.1.2.2: serialNumber must be a positive integer.
        serial[0] = (serial[0] & 0x7F) | 0x01;

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(1_735_689_600); // 2025-01-01T00:00:00Z fallback
        let not_before = unix_secs_to_utctime(now_secs.saturating_sub(86_400));
        // Clamp notAfter within UTCTime range (<= 2049-12-31) for strict RFC 5280 compatibility.
        let ten_years_later = now_secs
            .saturating_add(10 * 365 * 86_400)
            .min(2_524_521_600);
        let not_after = unix_secs_to_utctime(ten_years_later);

        let tbs_der = build_tbs_certificate(
            &serial,
            &not_before,
            &not_after,
            key_pair.public_key().as_ref(),
        )?;
        let sig = key_pair
            .sign(&rng, &tbs_der)
            .map_err(|_| TlsError::KeyGen)?;

        let sig_alg = der_ecdsa_sha256_alg_id();
        let sig_bit_string = der_bit_string(sig.as_ref());
        let mut cert_body =
            Vec::with_capacity(tbs_der.len() + sig_alg.len() + sig_bit_string.len());
        cert_body.extend_from_slice(&tbs_der);
        cert_body.extend_from_slice(&sig_alg);
        cert_body.extend_from_slice(&sig_bit_string);
        let cert_der = der_tlv(0x30, &cert_body);

        let key_pkcs8_der = pkcs8.as_ref().to_vec();
        let identity = Self::from_der(cert_der, key_pkcs8_der)?;
        Ok(identity)
    }

    /// Loads an existing DER certificate + PKCS#8 private key and validates them with `rustls`.
    pub fn from_der(cert_der: Vec<u8>, key_pkcs8_der: Vec<u8>) -> Result<Self, TlsError> {
        let cert_sha256 = cert_sha256_hex(&cert_der);
        let identity = Self {
            cert_der,
            key_pkcs8_der,
            cert_sha256,
        };
        // Eagerly verify `rustls` accepts this cert/key pair.
        let _ = identity.server_config()?;
        Ok(identity)
    }

    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    pub fn key_pkcs8_der(&self) -> &[u8] {
        &self.key_pkcs8_der
    }

    /// 64 lowercase hex chars of `SHA-256(cert_der)`.
    pub fn cert_sha256(&self) -> &str {
        &self.cert_sha256
    }

    /// Builds a `rustls::ServerConfig` restricted strictly to TLS 1.3.
    pub fn server_config(&self) -> Result<Arc<ServerConfig>, TlsError> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert = CertificateDer::from(self.cert_der.clone());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_pkcs8_der.clone()));
        let config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)?;
        Ok(Arc::new(config))
    }
}

/// Computes the 64 lowercase hex SHA-256 fingerprint of an X.509 DER certificate.
pub fn cert_sha256_hex(cert_der: &[u8]) -> String {
    hex::encode(Sha256::digest(cert_der))
}

/// Builds a `rustls::ClientConfig` (TLS 1.3 only) pinning a server certificate's SHA-256 hex digest.
pub fn pinned_client_config(expected_sha256_hex: &str) -> Result<Arc<ClientConfig>, TlsError> {
    let expected = expected_sha256_hex.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(TlsError::InvalidFingerprint);
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(PinnedCertVerifier {
        expected_sha256: expected,
        provider: provider.clone(),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[derive(Debug)]
struct PinnedCertVerifier {
    expected_sha256: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let actual = cert_sha256_hex(end_entity.as_ref());
        if compare_constant_time(actual.as_bytes(), self.expected_sha256.as_bytes()) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(RustlsError::General(
                "TLS server certificate SHA-256 fingerprint mismatch".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/* ------------------------------------------------------------------ */
/* Minimal RFC 5280 ASN.1 DER encoder for ECDSA P-256 X.509 v3        */
/* ------------------------------------------------------------------ */

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 6);
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xFF) as u8);
    }
    out.extend_from_slice(content);
    out
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut content = Vec::with_capacity(bytes.len() + 1);
    content.push(0x00); // zero unused bits
    content.extend_from_slice(bytes);
    der_tlv(0x03, &content)
}

fn der_ecdsa_sha256_alg_id() -> Vec<u8> {
    // OID 1.2.840.10045.4.3.2 (ecdsa-with-SHA256); RFC 5758 omits parameters.
    const OID_ECDSA_SHA256: &[u8] = &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
    der_tlv(0x30, OID_ECDSA_SHA256)
}

fn der_subject_public_key_info_p256(pubkey_uncompressed: &[u8]) -> Result<Vec<u8>, TlsError> {
    if pubkey_uncompressed.len() != 65 || pubkey_uncompressed[0] != 0x04 {
        return Err(TlsError::Der);
    }
    // OID 1.2.840.10045.2.1 (ecPublicKey) + OID 1.2.840.10045.3.1.7 (prime256v1)
    const ALG_CONTENT: &[u8] = &[
        0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01, // ecPublicKey
        0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07, // prime256v1
    ];
    let alg = der_tlv(0x30, ALG_CONTENT);
    let bit_str = der_bit_string(pubkey_uncompressed);
    let mut spki = Vec::with_capacity(alg.len() + bit_str.len());
    spki.extend_from_slice(&alg);
    spki.extend_from_slice(&bit_str);
    Ok(der_tlv(0x30, &spki))
}

fn der_name_cn(cn: &str) -> Vec<u8> {
    // OID 2.5.4.3 (commonName) + UTF8String
    let mut atv_content = vec![0x06, 0x03, 0x55, 0x04, 0x03];
    atv_content.extend_from_slice(&der_tlv(0x0C, cn.as_bytes()));
    let atv = der_tlv(0x30, &atv_content);
    let rdn = der_tlv(0x31, &atv);
    der_tlv(0x30, &rdn)
}

fn der_extensions() -> Vec<u8> {
    // 1. BasicConstraints (2.5.29.19), critical=TRUE, CA:FALSE
    let mut bc = vec![0x06, 0x03, 0x55, 0x1D, 0x13, 0x01, 0x01, 0xFF];
    bc.extend_from_slice(&der_tlv(0x04, &[0x30, 0x00]));
    let ext_bc = der_tlv(0x30, &bc);

    // 2. KeyUsage (2.5.29.15), critical=TRUE, digitalSignature (bit 0 = 0x80, 7 unused)
    let mut ku = vec![0x06, 0x03, 0x55, 0x1D, 0x0F, 0x01, 0x01, 0xFF];
    ku.extend_from_slice(&der_tlv(0x04, &[0x03, 0x02, 0x07, 0x80]));
    let ext_ku = der_tlv(0x30, &ku);

    // 3. ExtKeyUsage (2.5.29.37), id-kp-serverAuth (1.3.6.1.5.5.7.3.1)
    let eku_oids = der_tlv(
        0x30,
        &[0x06, 0x08, 0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01],
    );
    let mut eku = vec![0x06, 0x03, 0x55, 0x1D, 0x25];
    eku.extend_from_slice(&der_tlv(0x04, &eku_oids));
    let ext_eku = der_tlv(0x30, &eku);

    // 4. SubjectAltName (2.5.29.17): dNSName "phonecam.local" + iPAddress 127.0.0.1
    let mut san_list = Vec::new();
    san_list.extend_from_slice(&der_tlv(0x82, b"phonecam.local"));
    san_list.extend_from_slice(&der_tlv(0x87, &[127, 0, 0, 1]));
    let san_seq = der_tlv(0x30, &san_list);
    let mut san = vec![0x06, 0x03, 0x55, 0x1D, 0x11];
    san.extend_from_slice(&der_tlv(0x04, &san_seq));
    let ext_san = der_tlv(0x30, &san);

    let mut exts = Vec::new();
    exts.extend_from_slice(&ext_bc);
    exts.extend_from_slice(&ext_ku);
    exts.extend_from_slice(&ext_eku);
    exts.extend_from_slice(&ext_san);
    let exts_seq = der_tlv(0x30, &exts);
    der_tlv(0xA3, &exts_seq)
}

fn build_tbs_certificate(
    serial: &[u8; 16],
    not_before_utc: &[u8; 13],
    not_after_utc: &[u8; 13],
    pubkey_uncompressed: &[u8],
) -> Result<Vec<u8>, TlsError> {
    let mut tbs = Vec::with_capacity(512);
    // [0] EXPLICIT Version v3 (2)
    tbs.extend_from_slice(&[0xA0, 0x03, 0x02, 0x01, 0x02]);
    // serialNumber
    tbs.extend_from_slice(&der_tlv(0x02, serial));
    // signature
    tbs.extend_from_slice(&der_ecdsa_sha256_alg_id());
    // issuer
    let name = der_name_cn("PhoneCam Desktop");
    tbs.extend_from_slice(&name);
    // validity
    let mut validity = Vec::with_capacity(30);
    validity.extend_from_slice(&der_tlv(0x17, not_before_utc));
    validity.extend_from_slice(&der_tlv(0x17, not_after_utc));
    tbs.extend_from_slice(&der_tlv(0x30, &validity));
    // subject
    tbs.extend_from_slice(&name);
    // subjectPublicKeyInfo
    tbs.extend_from_slice(&der_subject_public_key_info_p256(pubkey_uncompressed)?);
    // extensions [3]
    tbs.extend_from_slice(&der_extensions());

    Ok(der_tlv(0x30, &tbs))
}

fn unix_secs_to_utctime(unix_secs: u64) -> [u8; 13] {
    let days = (unix_secs / 86_400) as i64;
    let rem = (unix_secs % 86_400) as u32;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil_from_days (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    let yy = (year % 100).clamp(0, 99) as u8;
    let mm = m as u8;
    let dd = d as u8;

    let mut out = [b'0'; 13];
    out[0] = b'0' + (yy / 10);
    out[1] = b'0' + (yy % 10);
    out[2] = b'0' + (mm / 10);
    out[3] = b'0' + (mm % 10);
    out[4] = b'0' + (dd / 10);
    out[5] = b'0' + (dd % 10);
    out[6] = b'0' + (hour as u8 / 10);
    out[7] = b'0' + (hour as u8 % 10);
    out[8] = b'0' + (min as u8 / 10);
    out[9] = b'0' + (min as u8 % 10);
    out[10] = b'0' + (sec as u8 / 10);
    out[11] = b'0' + (sec as u8 % 10);
    out[12] = b'Z';
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_identity_generates_valid_ecdsa_cert_and_sha256_pin() {
        let id = TlsIdentity::generate().expect("generate TLS identity");
        assert_eq!(id.cert_sha256().len(), 64);
        assert!(id
            .cert_sha256()
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        let reloaded = TlsIdentity::from_der(id.cert_der().to_vec(), id.key_pkcs8_der().to_vec())
            .expect("reload DER");
        assert_eq!(reloaded.cert_sha256(), id.cert_sha256());

        assert!(pinned_client_config(id.cert_sha256()).is_ok());
        assert!(matches!(
            pinned_client_config("short"),
            Err(TlsError::InvalidFingerprint)
        ));
    }

    #[test]
    fn utctime_formats_epoch_and_2049_cleanly() {
        assert_eq!(&unix_secs_to_utctime(0), b"700101000000Z");
        assert_eq!(&unix_secs_to_utctime(1_735_689_600), b"250101000000Z");
    }
}
