## ADDED Requirements

### Requirement: Runner-local image sweep

After readiness on deploy and every `image_sweep_interval` (default `10m`), the runner SHALL sweep its engine outside the coordinator loop. A pass SHALL NOT overlap another pass from that runner. The sweep SHALL try non-forced removal by ID, without implicit parent pruning, of eligible unused managed dangling images and tagged job images older than `image_job_min_age` (default `1h`). Runner-scoped prepared tags SHALL instead use `image_prepared_min_age` (default `1h`) and SHALL only be swept by the owning runner. Unlabelled and multi-tag images SHALL be kept. Configured images, exact current tags and active claims SHALL be kept by identity, not by inherited component labels or generic tag patterns. Runner version images are eligible only under the requirement for sweeping obsolete runner version images by identity. An unreadable claim store SHALL block deletion. The runner SHALL persist a reservation before deleting; unknown completion SHALL block retries and new claims for that ID across restarts.

The sweep, one-time job image cleanup, prepared image eviction and teardown, and legacy job image deletion SHALL hold a shared view of the accepted host config from resolving its image references through deletion. They SHALL protect the engine-resolved IDs as well as literal references. If resolving configured references faults, they SHALL NOT delete images. A missing reference is not an inspection fault. Reload SHALL NOT commit a new view during removal or change the image references while a durable sweep reservation remains unsettled. Legacy job image deletion and recorded prune SHALL persist the existing sweep reservation for the image ID before the engine mutation and retain it if completion is unknown. An acknowledged engine refusal SHALL clear the reservation without counting a removal. Recorded prune SHALL recheck that a planned tag still refers to the same image and is its sole tag, then remove by immutable ID without force. It SHALL NOT untag by name.

#### Scenario: Plain reload names an unused prepared image

- **WHEN** a plain reload commits a job image reference that the engine resolves to an old, unused prepared image
- **THEN** the next sweep and one-time cleanup keep that image even if the reference does not appear in its inventory tags

#### Scenario: A configured image inspection fails

- **WHEN** the engine faults while resolving a configured reference before a job image deletion
- **THEN** no image is deleted by that operation
- **AND** due teardown entries remain queued for retry

#### Scenario: A periodic pass with the default durations

- **WHEN** ten minutes have elapsed since the last pass started and no pass is in flight
- **THEN** the runner starts the next pass
- **AND** an otherwise eligible, unclaimed and unused prepared image older than one hour is removed, while a younger one is kept
- **AND** prepared images in use or protected by claims are kept regardless of age

#### Scenario: Plain reload changes the sweep durations

- **WHEN** a plain `wrq reload` commits a valid host config without a version switch
- **THEN** the next sweep check uses the reloaded interval measured from the last pass's start
- **AND** the next pass uses the reloaded job and prepared image age floors without changing an in-flight pass
- **AND** subsequent manual cleanup previews and applies use those same floors, with `--min-age` overriding the ordinary job image floor only

#### Scenario: Docker is slow during the sweep

- **WHEN** the sweep waits for the engine
- **THEN** the coordinator continues to serve lease renewals

#### Scenario: A prepared image approaches create without a claim

- **WHEN** a tokenless prepared start is about to create its containers
- **THEN** the runner inspects and durably claims the image ID before create
- **AND** an uncertain create leaves its claim protected

#### Scenario: The sweep removes an image after readiness

- **WHEN** an old prepared image was available at readiness but the sweep removed or reserved it before the start's claim
- **THEN** the runner records a pre-create failure and does not call Compose create
