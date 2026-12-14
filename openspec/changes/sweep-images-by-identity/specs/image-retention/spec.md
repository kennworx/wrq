## ADDED Requirements

### Requirement: Identity-based sweep protection

An inherited component label or a base, alias or engine tag pattern SHALL NOT pin an image. The periodic sweep SHALL protect configured image references and their resolved IDs, exact current job and engine pins, the runner versions kept by policy, images referenced by queued build keys or active image claims, and images used by containers. It SHALL defer shared build-tag deletion while queued build keys are unknown. A managed dangling image SHALL be a candidate only with trusted per-ID provenance from an ended local attempt, regardless of its inherited component label. The sweep SHALL keep managed candidates without that proof and report them as `unverified provenance`. The runner SHALL recheck a candidate before non-forced deletion by ID with implicit parent pruning disabled, and SHALL respect engine refusals including container use and dependent children. The final inspection cannot exclude direct engine writers: if one attaches the sole tag after inspection, the engine may still remove the ID.

#### Scenario: A job inherits the configured CI image's component label

- **WHEN** a job's unused derivative becomes dangling after losing its tag and the local ended attempt recorded that exact ID
- **THEN** the sweep can remove the derivative by ID
- **AND** the sweep keeps both the configured CI image and a foreign derivative with identical labels but no matching ID in the record

#### Scenario: A queued job has a build key but no claim yet

- **WHEN** a tagged image resolves the queued job's build key
- **THEN** the sweep keeps the image even if its age would otherwise make it eligible

### Requirement: Scheduled sweep progress

The scheduled sweep SHALL resolve dangling provenance as part of inventory, before starting the timed removal phase. It SHALL start no more than 128 removal attempts per pass and SHALL stop starting new attempts after ten seconds in the removal phase. If the window expires while persisting a reservation, it SHALL release that reservation without starting or counting a removal attempt. A later pass SHALL start after the last attempted ID and wrap at the end of the ordered inventory. Its report SHALL count remaining images by keep reason and show the number with no repository tag separately. Three consecutive completed sweeps over `image_count_warn` without a confirmed removal SHALL cause a warning. The new report fields SHALL be optional for compatibility.

#### Scenario: No reduction above the threshold

- **WHEN** three successive completed passes finish above the configured count and remove nothing
- **THEN** the runner warns and includes the number of consecutive passes in the report
- **AND** a confirmed removal or a count at or below the threshold resets the streak
