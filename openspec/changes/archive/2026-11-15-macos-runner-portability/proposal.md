## Why

Issue #41 reports that the runner cannot start jobs or apply disk-floor retention on macOS:
Linux's boot-id file and GNU-only `df` arguments break the local Docker tests.

## What Changes

- Preserve Linux boot identity and use the kernel boot-session UUID on macOS.
- Read available bytes using POSIX `df -Pk` on both platforms.
- Document local Docker image-pull access and macOS coreutils prerequisites, and audit the
  remaining platform-specific paths and commands.

## Capabilities

### Modified Capabilities
- `container-runner`: reboot detection and disk-floor retention on Linux and macOS.

## Impact

Runner host observations, regression tests and prerequisite documentation. No new dependency.
