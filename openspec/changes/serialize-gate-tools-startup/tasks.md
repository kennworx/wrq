## 1. Gate startup

- [x] Reproduce exit 70 with overlapping startup and Rust verification in a fake-tools fixture.
- [x] Serialize gate activation and verification, log the checked entry under the lock, and keep verification fail-closed.
- [x] Cover activation-to-activation handoff and avoid a second activation for TypeSpec.
- [x] Run the regression in the gate's checks step with a ten-second limit.
