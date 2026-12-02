// SPDX-License-Identifier: GPL-3.0-or-later
//! TLS client (head unit side). Deals only in raw TLS record bytes; framing lives elsewhere.

use std::io::{Read, Write};
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::client::ResolvesClientCert;
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, Error, SignatureScheme};

pub const CERT_PATH: &str = "/etc/oneauto/headunit.crt";
pub const KEY_PATH: &str = "/etc/oneauto/headunit.key";

#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    #[error("head-unit certificate file not found: {path} (copy it there, see docs/protocol/transport-and-session.md)")]
    MissingFile { path: String },
    #[error("head-unit certificate file unreadable or not valid PEM: {path}")]
    BadPem { path: String },
    /// main.rs logs it as "head-unit certificate <path> / key <path>: ...".
    #[error("the key does not match the certificate")]
    KeyMismatch,
    #[error("TLS error: {0}")]
    Rustls(String),
}

impl From<Error> for TlsError {
    fn from(e: Error) -> Self {
        TlsError::Rustls(e.to_string())
    }
}

/// The phone's certificate can't be verified, so accept any chain, and its handshake signature too (R90): checking a
/// signature against an unverified key proves nothing, and rustls' check parses the certificate with webpki, which
/// rejects phones' old-style ones (X.509 v1: UnsupportedCertVersion). LIVI and aasdk do the same in effect.
#[derive(Debug)]
struct AcceptAny(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// Always offers our certificate and key, whatever the phone asks for (R91).
#[derive(Debug)]
struct StaticCert(Arc<CertifiedKey>);

impl ResolvesClientCert for StaticCert {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
    fn has_certs(&self) -> bool {
        true
    }
}

#[derive(Debug)]
pub struct TlsClient {
    conn: ClientConnection,
}

fn read_file(path: &str, read: &impl Fn(&str) -> std::io::Result<Vec<u8>>) -> Result<Vec<u8>, TlsError> {
    read(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => TlsError::MissingFile { path: path.into() },
        _ => TlsError::BadPem { path: path.into() },
    })
}

impl TlsClient {
    pub fn from_files(cert: &str, key: &str) -> Result<Self, TlsError> {
        Self::from_files_with(cert, key, |p| std::fs::read(p))
    }

    /// `from_files`, reading each file with `read`: OneAuto's never waits on a FIFO planted on the data partition (oneauto::the data partition).
    pub fn from_files_with(cert: &str, key: &str, read: impl Fn(&str) -> std::io::Result<Vec<u8>>) -> Result<Self, TlsError> {
        let (c, k) = (read_file(cert, &read)?, read_file(key, &read)?);
        // from_pem labels failures "<cert pem>" / "<key pem>"; swap in the real path.
        Self::from_pem(&c, &k).map_err(|e| match e {
            TlsError::BadPem { path } => TlsError::BadPem { path: if path == "<cert pem>" { cert } else { key }.into() },
            e => e,
        })
    }

    pub fn from_pem(cert_pem: &[u8], key_pem: &[u8]) -> Result<Self, TlsError> {
        let certs = CertificateDer::pem_slice_iter(cert_pem)
            .collect::<Result<Vec<_>, _>>()
            .ok()
            .filter(|c| !c.is_empty())
            .ok_or_else(|| TlsError::BadPem { path: "<cert pem>".into() })?;
        let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(|_| TlsError::BadPem { path: "<key pem>".into() })?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let algs = provider.signature_verification_algorithms;
        // R91: CertifiedKey::new, not with_client_auth_cert, whose keys_match() parses our certificate with webpki,
        // which rejects the X.509 v1 that Android Auto head-unit certificates are. The key must still load, and match:
        // its SubjectPublicKeyInfo DER is a whole TLV inside the certificate, so a byte search needs no parser.
        let signer = provider.key_provider.load_private_key(key)?;
        if signer.public_key().is_some_and(|spki| !certs[0].windows(spki.len()).any(|w| w == &*spki)) {
            return Err(TlsError::KeyMismatch);
        }
        let ours = Arc::new(CertifiedKey::new(certs, signer));
        let config = ClientConfig::builder_with_provider(provider as Arc<CryptoProvider>)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAny(algs)))
            .with_client_cert_resolver(Arc::new(StaticCert(ours)));
        let name = ServerName::try_from("android-auto").expect("valid name");
        let mut conn = ClientConnection::new(Arc::new(config), name)?;
        conn.set_buffer_limit(None); // drain() empties the send buffer on every call, so memory stays bounded
        Ok(Self { conn })
    }

    /// ClientHello records.
    pub fn start(&mut self) -> Result<Vec<u8>, TlsError> {
        Ok(self.drain())
    }

    /// Feeds handshake records from the phone; returns records to send back (maybe empty).
    pub fn on_handshake(&mut self, records: &[u8]) -> Result<Vec<u8>, TlsError> {
        self.feed(records)?; // handshake-time plaintext is not expected; discarded
        Ok(self.drain())
    }

    pub fn is_handshaking(&self) -> bool {
        self.conn.is_handshaking()
    }

    /// The TLS version the phone chose, such as "TLSv1_2", once known.
    pub fn version(&self) -> Option<String> {
        self.conn.protocol_version().map(|v| format!("{v:?}"))
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, TlsError> {
        self.conn.writer().write_all(plaintext).map_err(|e| TlsError::Rustls(e.to_string()))?;
        Ok(self.drain())
    }

    pub fn decrypt(&mut self, records: &[u8]) -> Result<Vec<u8>, TlsError> {
        let (out, closed) = self.feed(records)?;
        if closed && out.is_empty() {
            return Err(closed_err());
        }
        Ok(out)
    }

    /// Returns (plaintext read so far, whether the phone closed cleanly). Plaintext is drained after
    /// every packet batch because rustls buffers only 16 KiB of it.
    fn feed(&mut self, mut records: &[u8]) -> Result<(Vec<u8>, bool), TlsError> {
        let (mut out, mut closed) = (Vec::new(), false);
        let mut buf = [0u8; 4096];
        loop {
            if !records.is_empty() {
                // After close_notify rustls consumes nothing; don't spin on it.
                if self.conn.read_tls(&mut records).map_err(|e| TlsError::Rustls(e.to_string()))? == 0 {
                    return Err(closed_err());
                }
                self.conn.process_new_packets()?;
            }
            loop {
                match self.conn.reader().read(&mut buf) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(n) => out.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => return Err(TlsError::Rustls(e.to_string())),
                }
            }
            if records.is_empty() || closed {
                return Ok((out, closed));
            }
        }
    }

    fn drain(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while self.conn.wants_write() {
            // Writing to a Vec cannot fail.
            let _ = self.conn.write_tls(&mut out);
        }
        out
    }
}

fn closed_err() -> TlsError {
    TlsError::Rustls("phone closed the TLS session".into())
}
