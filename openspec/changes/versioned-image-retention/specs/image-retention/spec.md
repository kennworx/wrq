## ADDED Requirements

### Requirement: Automatic retention uses authoritative version records

At its own start, each runner version SHALL record its expected image names and resolved image identities in one first-write-wins record. A usable record SHALL have the current format, the required job and checker names, and canonical identities for every expected name and the launcher. Earlier records without expected names SHALL be unusable. The automatic pass SHALL retain the running version and the newest remaining versions up to `[images] keep_versions` (default two, at least one). It SHALL use each retained version's own expected names and skip the whole pass if any retained version lacks a usable record. Only identities in usable records of non-retained versions can be selected for removal. The pass SHALL exclude admission and run at most once per day, with its last pass persisted across restarts. Each version switch SHALL be recorded at startup as a pending pass until a pass completes; switches inside the daily interval SHALL remain pending across subsequent switches and restarts.

#### Scenario: Missing kept record
- **WHEN** any retained version has no usable record
- **THEN** the automatic pass skips without removing any image

#### Scenario: An unrecorded outgoing version
- **WHEN** an outgoing version has no usable record
- **THEN** none of its image identities is eligible for automatic deletion

#### Scenario: A configured image also has an obsolete version tag
- **WHEN** a tag in the host config resolves to an image eligible by its obsolete version record
- **THEN** the automatic pass keeps the entire image and all its tags, including the content tag, regardless of the spelling of the configured reference or the identities captured at startup

#### Scenario: Several switches before a daily pass
- **WHEN** two version switches occur within one daily interval
- **THEN** both passes remain pending across a restart and complete separately when the daily limit allows

#### Scenario: Admission in progress
- **WHEN** a job is being admitted
- **THEN** automatic image retention does not run concurrently

### Requirement: Preview possible orphan images without adoption

The dry-run SHALL inventory image references without a `wrq.managed` label whose local names start `wrq-` or match `ruex-ci-<pid>-<timestamp>-job*` with numeric pid and timestamp. It SHALL also list dangling images with their sizes. Every listed image SHALL show its age from Docker's creation time, or unknown when that time cannot be read. The inventory SHALL run independently of managed-version records and SHALL NOT remove or adopt images. It SHALL say that removal needs `--adopt-unlabelled`, which is not available in this step.

#### Scenario: Missing managed records
- **WHEN** the managed preview refuses because version records are unavailable
- **THEN** the dry-run still lists the separate read-only orphan inventory

#### Scenario: Another tenant's named image
- **WHEN** an unlabelled named image does not match either pattern
- **THEN** the inventory does not list that name

#### Scenario: Dangling image
- **WHEN** the daemon reports an untagged, digest-free image as dangling
- **THEN** the inventory lists it as dangling with its size and age without removing it

#### Scenario: Untagged parent or digest-only image
- **WHEN** an untagged image is a parent or still has a repository digest
- **THEN** the inventory does not list it as dangling

### Requirement: Plan image retention without touching other ownership

The planner SHALL produce a keep or remove decision and reason for each inspected image reference, or the id of a dangling image. It SHALL NOT select an unmanaged image, an image outside the runner-image, ci-image, tla-image and quint-image components, or an image without a wrq version label for removal. It SHALL keep all references of an image if any container uses its id or any reference is protected by name.

#### Scenario: Other tenants and job-built images
- **WHEN** an unmanaged image and a managed job-built image are inspected
- **THEN** the plan keeps both without selecting their references for removal

#### Scenario: In-use or protected image
- **WHEN** a managed versioned image is used by a container or any one of its names is protected
- **THEN** the plan keeps every reference of that image

### Requirement: Retain the current and rollback versions

The planner SHALL retain the running version even when the requested retention count is zero. When the count permits, it SHALL retain the explicitly supplied previous version and fill remaining slots from older known versions in numeric order. It SHALL keep an image whose version label is retained, or whose id is needed by a retained version, except for stale version references on a needed image.

#### Scenario: One retained version
- **WHEN** the retention count is one and the current and previous versions have separate images
- **THEN** the plan keeps the current image and may select the previous image for removal

#### Scenario: Previous version retained for rollback
- **WHEN** the retention count is two and a previous version is supplied
- **THEN** the plan keeps images needed by both current and previous versions

### Requirement: Untag obsolete versions without deleting needed images

The recorded prune SHALL keep runner images and SHALL NOT untag them; they are handled only by the background sweep's runner version policy. For other images, the planner SHALL recognize a numeric `major.minor.patch` tag with an optional numeric `-suffix` as a wrq version tag independently of old needed-version records. For an image needed by a retained version, it SHALL select an older non-retained version tag for removal only when the tag differs from the image's content label. It SHALL preserve future version tags, non-version tags and at least one reference to the needed image.

#### Scenario: Old version record has already been removed
- **WHEN** an image needed by the current version has both a current tag and an old version tag absent from the needed-version map
- **THEN** the plan keeps the current tag and selects the old version tag for removal

#### Scenario: Needed image has only an old tag
- **WHEN** a retained version needs an image whose only reference is an old version tag
- **THEN** the plan keeps that reference until another reference exists

#### Scenario: Content tag resembles a version
- **WHEN** a needed image's content label matches a tag that resembles an old version
- **THEN** the plan keeps that content tag
