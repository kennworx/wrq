## ADDED Requirements

### Requirement: Shared image build operation

The runner SHALL resolve local Compose build inputs and share an image build by context, Dockerfile and build arguments, independently of job identity. Each image build SHALL use the host's `[build]` CPU quota and memory limit (defaults 4 CPUs and 8 GiB), without pinning or a time cap.

#### Scenario: Two requests share a build

- **WHEN** requests need the same build inputs on one runner
- **THEN** they observe the same in-flight build, elapsed time and duration since its last output
- **AND** dropping the requests does not stop the build or discard its result
- **AND** the build's input tree remains readable until the build ends even if the requesting jobs' input trees are removed

#### Scenario: A build fails

- **WHEN** a shared build ends unsuccessfully
- **THEN** its error outcome starts with `image build failed:` and includes its last 50 available output lines
- **AND** every request for the key can read the same failure tail and separate build log while they are retained under the attempt log retention policy
- **AND** the build requests removal of intermediate containers on normal exit, not on interruption

#### Scenario: A build uses the runner's local job image

- **WHEN** `FROM` names the configured `localhost/` job image, `wrq-job:current`, or the pinned generic job image content tag, literally or via a simple global build argument
- **THEN** the runner checks the reference on the build engine before starting the build and logs the store, written reference, resolved reference, and result
- **AND** promotion and rollback write `localhost/wrq-job:selected` before updating both `localhost/wrq-job:current` and `wrq-job:current`; the runner restores a missing spelling only from `selected` and records the repair
- **AND** if the requested image is still absent the build fails by name in the job log and outcome without attempting a registry pull

#### Scenario: Build logs under disk pressure

- **WHEN** free disk space is below the retention floor
- **THEN** the runner evicts finished build logs and their cached results oldest first
- **AND** it rechecks free space after each eviction and stops disk-driven eviction when the floor is met
- **AND** it keeps in-flight builds and their logs

#### Scenario: The runner already has an image

- **WHEN** the runner checks readiness for a build key whose image exists locally
- **THEN** it reports the image present without pulling or starting a build, unless an active build or retained failure already owns that key

#### Scenario: The runner has no image or build result

- **WHEN** the runner checks a key with no local image, active build or retained failure
- **THEN** it reports the image absent without starting a build
- **AND** a build request for the absent key starts one shared build

### Requirement: Image readiness before admission

The coordinator SHALL reserve no CPU ids or memory for a job until every required build image is present on its selected runner. A queued job waiting for a build SHALL report `building image (N)` in status and list responses, with `no output for N` when idle for at least 60 seconds. The job timeout SHALL not include build time.

#### Scenario: A submitted job needs a missing image

- **WHEN** its selected runner is still building the image
- **THEN** the job stays queued without CPU or memory reservations and its timeout has not started

### Requirement: Durable job-level build records

The runner SHALL number build output records monotonically within a build generation. Compaction SHALL keep the positions of retained records and represent omitted spans with sequenced markers. The coordinator SHALL retain the selected runner's build records and acknowledged positions by job, under the job log's retention policy.

#### Scenario: A probe resumes after compaction

- **WHEN** an image probe acknowledges an earlier position
- **THEN** it receives only later retained records and markers for omitted output, without repeating the acknowledged records

#### Scenario: A job restarts or changes placement

- **WHEN** a coordinator restarts, a waiting job changes placement, or the job is admitted
- **THEN** its retained records keep their job-level positions
- **AND** probing a previously acknowledged generation resumes after its last acknowledged position
- **AND** a job that joined a named build receives records from that generation rather than another job's retry

#### Scenario: A build fails or its requester leaves

- **WHEN** a build fails on the selected runner
- **THEN** each waiting job ends with `image build failed:` and can replay the last 50 available lines under log retention
- **AND** cancelling a waiting job does not stop the build or discard its result, even while the runner is copying the input tree
- **AND** a failure to retain the tail does not change the build error or stop admission of other jobs

#### Scenario: A Compose project name is taken during the build

- **WHEN** another project claims the prepared name before local admission
- **THEN** the job stays queued and resolves its image keys again with the next available project name
- **AND** the project claim does not block queue requests or admission of other jobs

#### Scenario: Local shared image eviction

- **WHEN** the build log reaches its retention age or free disk space falls below the retention floor
- **THEN** the local runner can evict the build image it owns if no queued or starting job needs it and no container uses it
- **AND** it leaves images owned by other tenants untouched
- **AND** a removal fault is reported per image and the runner retains its index for retry without stopping the service
- **AND** Docker calls for eviction do not block readiness checks or build completion for other keys

#### Scenario: The local service restarts during a build

- **WHEN** the service recovers a queued job whose build was interrupted
- **THEN** it checks again for the images and requests any still missing

#### Scenario: Placement during a pool build

- **WHEN** placement selects a pool runner for a job with a build declaration
- **THEN** it publishes the job archive to that runner to resolve image keys and request any missing build
- **AND** the job remains queued without reservations while the build runs, including across a coordinator restart
- **AND** if the selected host leaves the available pool, the job returns to normal placement without stopping the old runner's build

### Requirement: Opt-in build-to-attempt feed

HTTP client replay with `wrq-build-feed: 1` and exec wait with `build_feed: true` SHALL return retained build records before attempt output, even while the job is queued. Build records and their omission markers SHALL carry `service: "build:"`. Without opt-in, both transports SHALL keep their existing log and cursor behaviour.

The feed SHALL use the job-level build sequences unchanged and map attempt sequence `n` to `2^52 + n`. HTTP `seq` names the next record and `offset` the UTF-8 byte position in it; exec `after` acknowledges the last complete record or omitted span. Both start at zero. A reconnect before hand-over starts the attempt at its first record after consuming any unacknowledged build records. The jump between ranges is not an omission.

#### Scenario: A reader reconnects around admission

- **WHEN** a reader reconnects before, at, or after the transition to the attempt log
- **THEN** it receives the remaining records in order without repeating acknowledged output or skipping the first attempt record
- **AND** a job that ends during its build can finish the feed without an attempt

#### Scenario: Re-placement or compaction while reading

- **WHEN** a queued job moves to another runner or its retained build log is compacted
- **THEN** the cursor still identifies the same position in the job's feed
- **AND** the reader receives only later retained output and one marker per omitted span, including when a partially read record was removed

#### Scenario: Exec wait observes an expired attempt log

- **WHEN** the runner reports that retention expired the attempt log
- **THEN** the feed returns the expiration notice with a terminal cursor and does not repeat the notice after it is acknowledged
