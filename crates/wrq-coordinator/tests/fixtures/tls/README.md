# TLS test certificates

Public test-only keys and certificates: `ca.pem` signs `server.der` for `localhost`;
`untrusted.der` is signed by a different, uninstalled test CA. Both leaf keys are
unencrypted PKCS#8 DER and are not secrets. The fixtures expire in 2126.
