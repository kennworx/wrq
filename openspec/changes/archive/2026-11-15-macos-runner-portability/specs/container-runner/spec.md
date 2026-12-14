## ADDED Requirements

### Requirement: Observe host boot and disk space portably
The runner SHALL support Linux and macOS hosts with a local Docker daemon. It SHALL identify
the current boot using Linux's kernel boot id or macOS's kernel boot-session UUID, and preserve the
existing host-restarted outcome. Disk-floor retention SHALL measure available bytes using
POSIX `df -Pk` output. Failed commands or malformed observations SHALL return an error.

#### Scenario: Observe the same boot
- **WHEN** an attempt is recovered without a host reboot on Linux or macOS
- **THEN** its saved boot identity matches the current boot identity

#### Scenario: Calendar-clock correction within a boot
- **WHEN** the calendar clock moves forwards or backwards without a host reboot
- **THEN** the boot identity remains unchanged
- **AND** the runner does not end an active attempt as host restarted because of that correction

#### Scenario: Read disk space on either host
- **WHEN** `df -Pk` succeeds with Linux or macOS output
- **THEN** available space is the last line's fourth column multiplied by 1024 bytes
- **AND** inode columns or spaces in the mount path do not alter that value
