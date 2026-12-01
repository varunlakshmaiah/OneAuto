# aa-session test fixtures

Throwaway TLS keys and certificates, generated only for the tests by `python3 make-fixtures.py` (it calls `openssl`).
They are not secret and are not the Desktop Head Unit's certificate pair.

| File | What it is |
|---|---|
| `headunit-v1.crt`, `headunit-v1.key.txt` | A self-signed X.509 **version 1** certificate (CN `fake-headunit-v1-test-only`) and its RSA-2048 key (PEM, PKCS#8), the form of the head-unit certificate that rustls/webpki refuse to parse |
| `other-rsa.key.txt` | A second RSA-2048 key, used to check that a key not matching the certificate is refused |
| `phone-v1.crt.der`, `phone-v1.pkcs8.der` | A self-signed X.509 v1 certificate (CN `fake-phone-v1-test-only`) and its RSA-2048 key (DER, PKCS#8), as an old-style phone presents |

Run the script again to replace them; the tests need no other change.
