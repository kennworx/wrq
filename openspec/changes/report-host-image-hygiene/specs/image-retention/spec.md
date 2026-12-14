## ADDED Requirements

### Requirement: Report host image hygiene

The runner SHALL report the count of distinct image IDs, count labelled `wrq.managed=true`, estimated total inspected size (including shared layers), and start time and confirmed removals of the last image sweep with an inventory. `wrq status`, `wrq version --runner`, and the Hosts page SHALL reuse this report without requesting a fresh image inventory.

#### Scenario: Status reads the last sweep

- **WHEN** a sweep observes images with multiple tags and confirms a removal
- **THEN** the report counts each remaining image ID once and shows that the sweep removed one image

#### Scenario: Image count exceeds the warning threshold

- **WHEN** the reported count is strictly greater than the host's `image_count_warn` (default 300)
- **THEN** `wrq status` and the Hosts page show a warning without blocking admission
- **AND** if the sweep removed no images, its report explains why

#### Scenario: Image count is within the threshold

- **WHEN** the reported count is at or below the threshold
- **THEN** there is no image count warning
