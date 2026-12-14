## ADDED Requirements

### Requirement: Reclaim deadline

When a service pass selects a reclaim for fresh admission or thaw on a host, the coordinator SHALL start a 60-second reporting deadline before checking whether the borrowers have settled their starts or confirmed their moves. Retries for the same continuously selected model on that host SHALL NOT restart the clock.

#### Scenario: Confirmation is missing at the deadline

- **WHEN** a selected reclaim is still unconfirmed in a service pass at or after its deadline
- **THEN** the waiting reason names the expired deadline, host, CPU IDs and planned borrowers, and the coordinator logs the escalation once for that wait
- **AND** the model remains queued or frozen rather than using potentially occupied IDs
- **AND** safe retries and normal per-host placement continue without bypassing the CPU and load checks

#### Scenario: The host confirms the reclaim

- **WHEN** the selected host confirms the current reclaim
- **THEN** the coordinator clears the reclaim warning and proceeds with admission or thaw if still eligible, even if the reclaim had exceeded the reporting deadline
