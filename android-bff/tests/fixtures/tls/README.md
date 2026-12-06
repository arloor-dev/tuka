# TLS Test Fixtures

This directory documents TLS test fixture expectations.

- Test certificates and keys are generated dynamically in tests using `rcgen`.
- Do not commit real private keys or production certificates into this directory.
- Generated fixture filenames typically use:
  - `tls.crt`
  - `tls.key`

The dynamic generation lives in `tests/common/tls.rs`.
