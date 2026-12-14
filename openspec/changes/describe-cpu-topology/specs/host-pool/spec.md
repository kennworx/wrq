## ADDED Requirements

### Requirement: Preserve the job-file name for admission

The ledger's waiting record SHALL retain the job-file name with the request, including when a pool considers that request on a host. It SHALL survive state serialization. An older waiting record without the name SHALL load with an unknown name; when a coordinator restores a stored job it SHALL fill a missing name from that job's record. This SHALL NOT change CPU allocation.

#### Scenario: Named pool job

- **WHEN** a named job is queued and the pool constructs a host ledger view
- **THEN** that host's waiting record has the job-file name

#### Scenario: Older state without a name

- **WHEN** an older ledger waiting record has no name field
- **THEN** it loads with an unknown name and can still be admitted

### Requirement: Pure topology-aware CPU choice

The pure CPU choice SHALL select one core kind when mixing is disabled. Performance CPUs SHALL be selected as complete sibling sets, rounding up an odd request when necessary; a core whose sibling is busy SHALL NOT be selected. Efficiency CPUs SHALL be selected individually. A required kind SHALL remain required even when mixing is enabled; a preference MAY fall back to the other kind or mix when enabled. With no preference and mixing enabled, the choice SHALL preserve the existing logical-CPU selection; with mixing disabled it SHALL try performance first. The choice SHALL use the one-kind singleton topology supplied by the runner's unknown-source fallback. Unsatisfied requests SHALL return a reason naming available counts, without claiming a one-kind constraint when mixing is allowed. For exclusive container jobs using home CPUs, the ledger SHALL use this rule when topology is available, using `[cpus] policy` and `mix` with optional `[cpus.jobs]` overrides keyed by job-file name. The defaults SHALL be `any` and `mix = true`, preserving existing admission; without topology the previous choice SHALL remain in force. Tests-pool shares and TLA and Quint choices SHALL retain their existing rules. When lending TLA CPUs to a container job with known topology, the ledger SHALL lend only complete performance cores and count every lent logical CPU against the lending cap. It SHALL keep the job on one kind unless mixing is enabled, and SHALL apply the job's policy to the choice. With `any` and mixing enabled, it SHALL use idle home CPUs first and borrow only the shortfall, rounded up to whole cores. When a full tests pool cannot admit the job and the loan cannot fill the request, its waiting reason SHALL describe the pool. A host with no trustworthy topology SHALL retain the previous lending rule. A blocked job's existing waiting reason SHALL carry the choice's reason. An admission rounded to whole cores SHALL retain the original request and the granted CPU count, and the server SHALL provide the clause `asked N CPUs, got M: whole cores`. `wrq status`, `wrq ls` and the Jobs page SHALL print that clause; an unrounded admission SHALL carry no rounding clause.

#### Scenario: An exclusive job selects its configured kind

- **WHEN** a named container job has a `require-performance` override and whole performance cores are free among its home CPUs
- **THEN** the ledger admits it on complete performance cores

#### Scenario: A required kind is unavailable

- **WHEN** only efficiency CPUs are free and a named job requires performance CPUs
- **THEN** it waits with the topology choice's reason in its existing waiting reason

#### Scenario: A container job borrows performance cores

- **WHEN** a container job cannot use enough general CPUs, lending is allowed and complete performance cores are available on the TLA side within the cap
- **THEN** it borrows complete cores, and uses no efficiency CPUs unless mixing is enabled

#### Scenario: A sibling is held

- **WHEN** a TLA job holds one thread of a performance core
- **THEN** the other thread is not lendable

#### Scenario: An odd performance request

- **WHEN** seven performance CPUs are requested and four complete two-thread cores are free
- **THEN** the choice returns all eight threads, the admission records seven requested and eight granted, and the job is shown with `asked 7 CPUs, got 8: whole cores`

#### Scenario: A sibling is busy

- **WHEN** only one thread of each performance core is free and performance is required
- **THEN** the choice waits rather than splitting any core

#### Scenario: Mixing does not override a requirement

- **WHEN** performance is required but only efficiency CPUs can satisfy the request, even with mixing enabled
- **THEN** the choice waits for performance CPUs

### Requirement: Report CPU topology

A runner SHALL select its CPU topology at startup from the host config override when supplied, otherwise from sysfs. If sysfs cannot be read or parsed, it SHALL use a topology in which every configured CPU is its own core and all CPUs have one kind. The runner SHALL log the selected source and any configured CPU ids absent from successfully read sysfs, without refusing startup. A changed override takes effect at the next runner start.

The runner SHALL include its selected topology in its `runner-info` reply; the coordinator SHALL record it for the answering host. An older reply without topology SHALL remain readable. The combined service SHALL record its local runner's topology in its host ledger. This information SHALL NOT change admission.

The hosts record SHALL expose the source (`sysfs`, `host_config` or `unknown`) and each logical CPU's core kind, core id and sibling ids. When topology is unknown, the record SHALL report the kind as unknown. `wrq hosts` SHALL summarize the kinds and siblings and annotate each home CPU range with its kinds, warning when a range mixes kinds. Its JSON form SHALL return the structured host records. The Hosts page SHALL show the reported kind and siblings for each CPU by configured set, with bounded display and an unknown or unavailable indication where appropriate. The initial HTTP path uses the configured coordinator URL; Docker-exec access is a following step.

#### Scenario: Display a hybrid host

- **WHEN** the runner reports performance siblings 0-1 through 14-15 and efficiency CPUs 16-31
- **THEN** the host record identifies their kinds and siblings, `wrq hosts` summarizes both kinds and annotates each home CPU range, and the Hosts page displays those reported kinds and siblings by set

#### Scenario: Display unknown topology

- **WHEN** no trustworthy topology is available
- **THEN** `wrq hosts` and the host record say unknown rather than claiming a core kind

#### Scenario: The override takes precedence

- **WHEN** a runner starts with both sysfs topology and a configured override
- **THEN** it uses and reports the override and logs that the host config was the source

#### Scenario: Sysfs is unavailable

- **WHEN** a runner has no override and sysfs cannot be read
- **THEN** it starts with one kind and one core per configured CPU and logs that topology is unknown

#### Scenario: A configured CPU does not exist

- **WHEN** a configured CPU id is absent from a successfully read sysfs topology
- **THEN** the runner logs the missing id and starts normally

#### Scenario: A pool runner answers

- **WHEN** a runner sends a topology in `runner-info`
- **THEN** the coordinator records it for that host
