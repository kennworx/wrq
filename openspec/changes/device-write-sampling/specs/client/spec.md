## ADDED Requirements

### Requirement: Live job writes in the client

The client SHALL show live attempt writes for running jobs in status and list output, with unknown distinct from zero. JSON SHALL include the live usage when known; ended jobs SHALL show their final recorded total.

#### Scenario: A running attempt has written data

- **WHEN** its live usage reports 100 MiB written
- **THEN** status and list output SHALL show `written 100 MiB`

### Requirement: Host device writes in the client

`wrq hosts` SHALL show each host's device write measurements and threshold from the host view, marking warnings and distinguishing unknown figures and unconfigured devices. Its JSON form SHALL retain the structured host view.

#### Scenario: Device is not configured

- **WHEN** a host has no configured device
- **THEN** the command SHALL show `disk: not configured`
