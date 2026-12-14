## ADDED Requirements

### Requirement: Fresh submission after resume failure

`wrq submit --from ID --size SIZE` SHALL request a replacement from the coordinator without reading a local declaration. The paused report SHALL show the exact command at the next smaller size when the saved inputs are available, and SHALL also offer cancellation. If inputs are unavailable or the size is small or unknown, it SHALL offer cancellation only.

#### Scenario: A medium model check fails to resume

- **WHEN** the paused check's declaration and packaged inputs are available
- **THEN** the CLI and page show `wrq submit --from ID --size small` and offer `wrq cancel ID` as the alternative
