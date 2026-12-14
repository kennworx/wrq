## ADDED Requirements

### Requirement: Bound configured image inventory inspection

Image inventory inspection SHALL use bounded batches (default 100 IDs, configured for startup recording, scheduled sweeps and version retention, and job image cleanup by `image_inspect_batch`). Other administrative inventories use the default. Each call SHALL have its own 30-second deadline. A failed batch SHALL be retried once; a final error SHALL identify the batch and its first ID without printing its argv or ID list. The existing handling of vanished objects SHALL remain safe. Both the combined service and the standalone runner SHALL defer recording until ready and report `batch n of m` in `startup.log`; the combined service SHALL also expose it in `wrq version --runner`. Total elapsed time SHALL NOT by itself fail recording; the planned live-switch wait limit still applies. Scheduled version retention SHALL NOT consume the daily pass while recording is in flight, even when the outgoing runner stops waiting for recording to finish before a live switch.

#### Scenario: A large inventory completes after readiness

- **WHEN** the configured image inventory takes several batches to inspect
- **THEN** the service remains ready, reports batch progress, and publishes the record only after the complete inventory is available

#### Scenario: A batch fails on both attempts

- **WHEN** a batch still fails after one retry and cannot be resolved as vanished objects
- **THEN** recording reports the failed batch without its ID list and does not publish a partial record
