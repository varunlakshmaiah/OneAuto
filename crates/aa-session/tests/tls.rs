// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use aa_session::tls::TlsClient;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::crypto::ring::sign::any_supported_type;

use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{RootCertStore, ServerConfig, ServerConnection};

fn fake_phone_and_client() -> (ServerConnection, TlsClient) {
    phone(&[&rustls::version::TLS12, &rustls::version::TLS13])
}

fn phone(versions: &[&'static rustls::SupportedProtocolVersion]) -> (ServerConnection, TlsClient) {
    let srv_key = KeyPair::generate().unwrap();
    let srv = CertificateParams::new(vec!["android-auto".into()]).unwrap().self_signed(&srv_key).unwrap();
    phone_with(versions, srv.der().to_vec(), srv_key.serialize_der())
}

/// The fake phone with its own certificate (DER) and PKCS#8 key.
fn phone_with(versions: &[&'static rustls::SupportedProtocolVersion], srv_cert: Vec<u8>, srv_key: Vec<u8>) -> (ServerConnection, TlsClient) {
    // Test CA signs the head-unit (client) certificate.
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(vec![]).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();

    let hu_key = KeyPair::generate().unwrap();
    let hu = CertificateParams::new(vec!["headunit".into()])
        .unwrap()
        .signed_by(&hu_key, &Issuer::from_params(&ca_params, &ca_key))
        .unwrap();

    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(roots.into(), provider.clone())
        .build()
        .unwrap();
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .unwrap()
        .with_client_cert_verifier(verifier)
        // CertifiedKey::new, not with_single_cert, whose key check parses the certificate with webpki: a real phone
        // doesn't run webpki on its own certificate.
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(CertifiedKey::new(
            vec![CertificateDer::from(srv_cert)],
            any_supported_type(&PrivateKeyDer::try_from(srv_key).unwrap()).unwrap(),
        ))));
    let server = ServerConnection::new(Arc::new(config)).unwrap();
    let client = TlsClient::from_pem(hu.pem().as_bytes(), hu_key.serialize_pem().as_bytes()).unwrap();
    (server, client)
}

fn pump_server(server: &mut ServerConnection, mut bytes: &[u8]) -> Vec<u8> {
    while !bytes.is_empty() {
        server.read_tls(&mut bytes).unwrap();
        server.process_new_packets().unwrap();
    }
    let mut out = Vec::new();
    while server.wants_write() {
        server.write_tls(&mut out).unwrap();
    }
    out
}

fn handshake(client: &mut TlsClient, server: &mut ServerConnection) {
    let mut to_server = client.start().unwrap();
    for _ in 0..10 {
        let to_client = pump_server(server, &to_server);
        to_server = client.on_handshake(&to_client).unwrap();
        if !client.is_handshaking() && !server.is_handshaking() && to_server.is_empty() {
            return;
        }
    }
    // Final client flight (Finished) may still need delivering.
    pump_server(server, &to_server);
}

fn handshaken() -> (ServerConnection, TlsClient) {
    let (mut s, mut c) = fake_phone_and_client();
    handshake(&mut c, &mut s);
    (s, c)
}

#[test]
fn handshake_completes_with_client_certificate() {
    let (server, client) = handshaken();
    assert!(!client.is_handshaking());
    assert!(server.peer_certificates().is_some());
}

/// For the "TLS handshake complete" log line.
#[test]
fn version_names_the_negotiated_tls_version() {
    for (versions, name) in [(&[&rustls::version::TLS12][..], "TLSv1_2"), (&[&rustls::version::TLS13][..], "TLSv1_3")] {
        let (mut server, mut client) = phone(versions);
        handshake(&mut client, &mut server);
        assert_eq!(client.version().as_deref(), Some(name));
    }
}

#[test]
fn data_round_trips_both_ways() {
    use std::io::{Read, Write};
    let (mut server, mut client) = handshaken();
    let rec = client.encrypt(b"hello").unwrap();
    pump_server(&mut server, &rec);
    let mut buf = [0u8; 16];
    let n = server.reader().read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"hello");

    server.writer().write_all(b"world").unwrap();
    let mut out = Vec::new();
    while server.wants_write() {
        server.write_tls(&mut out).unwrap();
    }
    assert_eq!(client.decrypt(&out).unwrap(), b"world");
}

#[test]
fn garbage_records_are_an_error() {
    let (_s, mut client) = handshaken();
    assert!(client.decrypt(&[0x17, 0x03, 0x03, 0x00, 0x05, 1, 2, 3, 4, 5]).is_err());
}

#[test]
fn missing_cert_names_the_path() {
    let err = TlsClient::from_files("/nonexistent/headunit.crt", "/nonexistent/headunit.key").unwrap_err();
    assert!(err.to_string().contains("/nonexistent/headunit.crt"), "{err}");
}

#[test]
fn bad_pem_names_the_path() {
    let dir = std::env::temp_dir();
    let (cert, key) = (dir.join("oneauto_bad.crt"), dir.join("oneauto_bad.key"));
    std::fs::write(&cert, "not a certificate").unwrap();
    std::fs::write(&key, "not a key").unwrap();
    let err = TlsClient::from_files(cert.to_str().unwrap(), key.to_str().unwrap()).unwrap_err();
    assert!(err.to_string().contains(cert.to_str().unwrap()), "{err}");
}

fn server_write(server: &mut ServerConnection, data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    server.writer().write_all(data).unwrap();
    let mut out = Vec::new();
    while server.wants_write() {
        server.write_tls(&mut out).unwrap();
    }
    out
}

#[test]
fn close_notify_then_decrypt_is_an_error() {
    let (mut server, mut client) = handshaken();
    server.send_close_notify();
    let mut out = Vec::new();
    server.write_tls(&mut out).unwrap();
    assert!(client.decrypt(&out).is_err());
    assert!(client.decrypt(&[0x17, 0x03, 0x03, 0x00, 0x05, 1, 2, 3, 4, 5]).is_err());
    assert!(client.decrypt(&[0u8; 10_000]).is_err());
}

#[test]
fn large_record_batch_decrypts_whole() {
    let (mut server, mut client) = handshaken();
    let data = vec![7u8; 40_000];
    let wire = server_write(&mut server, &data);
    assert_eq!(client.decrypt(&wire).unwrap(), data);
}

#[test]
fn large_encrypt_works() {
    use std::io::Read;
    let (mut server, mut client) = handshaken();
    let wire = client.encrypt(&[0; 100_000]).unwrap();
    let mut got = 0;
    let mut bytes = &wire[..];
    while !bytes.is_empty() {
        server.read_tls(&mut bytes).unwrap();
        server.process_new_packets().unwrap();
        let mut buf = [0u8; 4096];
        loop {
            match server.reader().read(&mut buf) {
                Ok(n) if n > 0 => got += n,
                _ => break,
            }
        }
    }
    assert_eq!(got, 100_000);
}

#[test]
fn tls12_handshake_and_data() {
    use rustls::ProtocolVersion;
    let (mut server, mut client) = phone(&[&rustls::version::TLS12]);
    handshake(&mut client, &mut server);
    assert_eq!(server.protocol_version(), Some(ProtocolVersion::TLSv1_2));
    let wire = server_write(&mut server, b"world");
    assert_eq!(client.decrypt(&wire).unwrap(), b"world");
}

/// Phones present old-style certificates, which webpki rejects: an X.509 v1 one here (a throwaway self-signed RSA
/// pair, tests/fixtures). The head unit accepts any phone certificate, so the handshake must still complete (R90).
fn v1_phone(versions: &[&'static rustls::SupportedProtocolVersion]) -> (ServerConnection, TlsClient) {
    let cert = include_bytes!("fixtures/phone-v1.crt.der").to_vec();
    phone_with(versions, cert, include_bytes!("fixtures/phone-v1.pkcs8.der").to_vec())
}

fn try_handshake(client: &mut TlsClient, server: &mut ServerConnection) -> Result<(), aa_session::tls::TlsError> {
    let mut to_server = client.start()?;
    for _ in 0..10 {
        let to_client = pump_server(server, &to_server);
        to_server = client.on_handshake(&to_client)?;
        if !client.is_handshaking() && !server.is_handshaking() && to_server.is_empty() {
            return Ok(());
        }
    }
    pump_server(server, &to_server);
    Ok(())
}

#[test]
fn x509_v1_phone_certificate_is_accepted_tls12() {
    let (mut s, mut c) = v1_phone(&[&rustls::version::TLS12]);
    try_handshake(&mut c, &mut s).map_err(|e| format!("{e:?}")).unwrap();
    assert!(!c.is_handshaking());
}

#[test]
fn x509_v1_phone_certificate_is_accepted_tls13() {
    let (mut s, mut c) = v1_phone(&[&rustls::version::TLS13]);
    try_handshake(&mut c, &mut s).map_err(|e| format!("{e:?}")).unwrap();
    assert!(!c.is_handshaking());
}

/// A phone that requests a client certificate and accepts whichever it gets, as phones do with head units' X.509 v1
/// DHU certificates (webpki rejects v1).
#[derive(Debug)]
struct AnyClient(Vec<rustls::SignatureScheme>);

impl rustls::server::danger::ClientCertVerifier for AnyClient {
    fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::server::danger::ClientCertVerified, rustls::Error> {
        Ok(rustls::server::danger::ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.clone()
    }
}

const HU_V1_CERT: &[u8] = include_bytes!("fixtures/headunit-v1.crt");
const HU_V1_KEY: &[u8] = include_bytes!("fixtures/headunit-v1.key.txt");

#[test]
fn x509_v1_headunit_certificate_loads() {
    // R91: the DHU certificate is X.509 v1; rustls' keys_match() parses it with webpki and refuses it.
    TlsClient::from_pem(HU_V1_CERT, HU_V1_KEY).map_err(|e| format!("{e:?}")).unwrap();
}

#[test]
fn x509_v1_headunit_certificate_completes_handshake() {
    for versions in [&[&rustls::version::TLS12][..], &[&rustls::version::TLS13][..]] {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let schemes = provider.signature_verification_algorithms.supported_schemes();
        let srv_key = KeyPair::generate().unwrap();
        let srv = CertificateParams::new(vec!["android-auto".into()]).unwrap().self_signed(&srv_key).unwrap();
        let config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .unwrap()
            .with_client_cert_verifier(Arc::new(AnyClient(schemes)))
            .with_single_cert(vec![srv.der().clone()], PrivateKeyDer::try_from(srv_key.serialize_der()).unwrap())
            .unwrap();
        let mut s = ServerConnection::new(Arc::new(config)).unwrap();
        let mut c = TlsClient::from_pem(HU_V1_CERT, HU_V1_KEY).map_err(|e| format!("{e:?}")).unwrap();
        try_handshake(&mut c, &mut s).map_err(|e| format!("{e:?}")).unwrap();
        assert!(!c.is_handshaking() && !s.is_handshaking());
        // The phone got our certificate.
        let ours = CertificateDer::pem_slice_iter(HU_V1_CERT).next().unwrap().unwrap();
        assert_eq!(s.peer_certificates().unwrap()[0], ours);
    }
}

/// The hw-fixes review: a key that is not the certificate's fails at load, by comparing public keys (no webpki, so
/// the v1 certificate is fine), not later with an opaque alert from the phone.
#[test]
fn mismatched_headunit_key_fails_at_load() {
    let other = KeyPair::generate().unwrap().serialize_pem();
    let e = TlsClient::from_pem(HU_V1_CERT, other.as_bytes()).unwrap_err();
    assert!(matches!(e, aa_session::tls::TlsError::KeyMismatch), "{e:?}");
    assert_eq!(e.to_string(), "the key does not match the certificate");
}

/// M10: two RSA keys (so not an algorithm check), and an EC certificate with its own key (no false mismatch).
#[test]
fn rsa_mismatch_and_ec_pair() {
    let other = include_bytes!("fixtures/other-rsa.key.txt");
    assert!(matches!(TlsClient::from_pem(HU_V1_CERT, other), Err(aa_session::tls::TlsError::KeyMismatch)));
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["hu".into()]).unwrap().self_signed(&key).unwrap();
    TlsClient::from_pem(cert.pem().as_bytes(), key.serialize_pem().as_bytes()).unwrap();
}
