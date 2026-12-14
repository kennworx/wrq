## Implementation
- [x] Reproduce POSIX disk-output parsing failures before changing behavior
- [x] Preserve Linux boot identity and add macOS boot-session UUID observation
- [x] Reproduce false reboot detection on clock correction and verify the boot-session fix
- [x] Parse POSIX available blocks and test invalid observations
- [x] Audit platform assumptions and document Docker/network/coreutils prerequisites
- [x] Self-review, run checks and archive the completed change

Linux validation: clippy clean and all 225 gate tests, CRAP, coverage and docs passed.
macOS execution was not available on this Host; its clippy/gate result remains to be confirmed
separately by the owner.
