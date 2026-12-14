## ADDED Requirements

### Requirement: CPU reading availability in status
`wrq status` SHALL report when a live CPU reading is missing or older than 40 seconds, including the age of the last reading when known. Its JSON output SHALL omit the live meter in that case and omit the age if there was no reading.

#### Scenario: Stale reading in status
- **WHEN** status displays a running job whose last CPU reading was 44 seconds ago
- **THEN** text output shows `no reading, last 44 s ago` and JSON has no `meter` and has `cpu_reading_age_s` of 44
