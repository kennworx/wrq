## ADDED Requirements

### Requirement: Known-good runner build pins

Known-good fallback enrollment SHALL require advertised support for the launcher's retention pins. The launcher SHALL retain the last two distinct enrolled builds in its startup history. When pins are present or history cannot be read, ordinary startup SHALL skip volume binaries that cannot demonstrate pin support, log why, and continue selection, including the pin-aware image. With no pins, ordinary selection SHALL remain unchanged. The launcher SHALL still pass its selected version and protocol to every supervised child. Pin-aware build retention SHALL protect pinned builds in addition to its existing protections.

#### Scenario: Legacy binary starts normally without pins
- **WHEN** a volume binary does not advertise pin support and there are no pins
- **THEN** it is not enrolled as a known-good fallback target, and ordinary startup eligibility is unchanged

#### Scenario: Legacy pruner cannot start with pins at risk
- **WHEN** ordinary startup finds existing pins and would otherwise select a volume binary without pin support
- **THEN** the launcher logs and skips it and tries the next eligible volume binary or the image if none remains

#### Scenario: Live switch to a pin-unaware version
- **WHEN** a reload, apply, or manual rollback targets a binary without pin support while a launcher supervises the runner, pins exist, or their history cannot be read
- **THEN** the runner SHALL refuse authorization before draining, even if a supervising launcher has not yet published its first pin

#### Scenario: Known-good builds are older than the retention window
- **WHEN** pin-aware build retention runs with two known-good pins outside its newest-build window
- **THEN** both pinned build directories remain and unprotected old builds are still removable

#### Scenario: Pin history cannot be read
- **WHEN** the launcher history exists but is unreadable or malformed, including a duplicate `good` field
- **THEN** the build pruner reports the problem and does not delete any build directory in that pass
