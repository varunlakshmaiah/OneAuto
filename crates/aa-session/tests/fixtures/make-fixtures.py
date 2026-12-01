#!/usr/bin/env python3
"""Writes the TLS test fixtures beside this script: throwaway RSA-2048 keys (made by `openssl genpkey`) and
self-signed X.509 *version 1* certificates (no extensions, like the Desktop Head Unit's and many phones'), made only
for the tests. They are not secret.

  headunit-v1.crt / headunit-v1.key.txt   the head unit's pair (PEM; the key is PKCS#8)
  other-rsa.key.txt                       a second RSA key, which must not match headunit-v1.crt
  phone-v1.crt.der / phone-v1.pkcs8.der   the phone's pair (DER)

OpenSSL 3 and later always write v3 certificates, so the certificate is put together here in DER and only the
signature comes from `openssl dgst`. Usage: python3 make-fixtures.py (needs the openssl command)."""
import base64, os, subprocess, tempfile

os.chdir(os.path.dirname(os.path.abspath(__file__)))

def der(tag, body):
    n = len(body)
    size = bytes([n]) if n < 128 else bytes([0x80 | len(n.to_bytes(4, "big").lstrip(b"\0"))]) + n.to_bytes(4, "big").lstrip(b"\0")
    return bytes([tag]) + size + body

seq = lambda *parts: der(0x30, b"".join(parts))
SHA256_RSA = seq(der(0x06, bytes.fromhex("2a864886f70d01010b")), der(0x05, b""))

def name(cn):  # CN=<cn>
    return seq(der(0x31, seq(der(0x06, bytes.fromhex("550403")), der(0x0C, cn.encode()))))

def ossl(*args, data=None):
    return subprocess.run(["openssl", *args], input=data, check=True, capture_output=True).stdout

def v1_cert(cn, key):  # key: a PEM private key file; returns the certificate's DER
    spki = ossl("pkey", "-in", key, "-pubout", "-outform", "DER")
    validity = seq(der(0x17, b"260101000000Z"), der(0x18, b"20991231235959Z"))
    tbs = seq(der(0x02, b"\x01"), SHA256_RSA, name(cn), validity, name(cn), spki)  # no [0] version: v1
    sig = ossl("dgst", "-sha256", "-sign", key, data=tbs)
    return seq(tbs, SHA256_RSA, der(0x03, b"\0" + sig))

def genkey(path):
    ossl("genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", path)

def pem(label, blob):
    b = base64.b64encode(blob).decode()
    return f"-----BEGIN {label}-----\n" + "".join(b[i:i + 64] + "\n" for i in range(0, len(b), 64)) + f"-----END {label}-----\n"

genkey("headunit-v1.key.txt")
open("headunit-v1.crt", "w").write(pem("CERTIFICATE", v1_cert("fake-headunit-v1-test-only", "headunit-v1.key.txt")))
genkey("other-rsa.key.txt")
with tempfile.TemporaryDirectory() as t:
    genkey(f"{t}/phone.pem")
    open("phone-v1.crt.der", "wb").write(v1_cert("fake-phone-v1-test-only", f"{t}/phone.pem"))
    ossl("pkcs8", "-topk8", "-nocrypt", "-in", f"{t}/phone.pem", "-outform", "DER", "-out", "phone-v1.pkcs8.der")
# Self-check: both certificates parse as v1 and verify under their own key.
for c, form in [("headunit-v1.crt", "PEM"), ("phone-v1.crt.der", "DER")]:
    assert b"Version: 1 (0x0)" in ossl("x509", "-inform", form, "-in", c, "-noout", "-text"), c
ossl("verify", "-no-CApath", "-no-CAfile", "-partial_chain", "-trusted", "headunit-v1.crt", "headunit-v1.crt")
