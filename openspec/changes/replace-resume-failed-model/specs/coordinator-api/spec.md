## ADDED Requirements

### Requirement: Submit a fresh attempt from saved inputs

The coordinator SHALL accept a scoped replacement only for a `ResumeFailed` or ended model job and a smaller size. It SHALL use the original saved declaration and packaged model, not any reference alias. Acceptance SHALL retire any old pause only after the new attempt has been accepted, without resuming from its checkpoint. The content id and archive retention policy SHALL remain unchanged.

#### Scenario: Saved inputs are unavailable or the fresh run is refused

- **WHEN** replacement cannot read its saved inputs or cannot accept the fresh run
- **THEN** it reports the reason and leaves the paused job and checkpoint unchanged
