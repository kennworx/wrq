## ADDED Requirements

### Requirement: Coordinator placement grants and take-back

Negotiation SHALL be automatic. There is no operator switch.

The coordinator SHALL ask an eligible runner to prepare an eligible first attempt without starting it. The runner SHALL advertise support for both preparation and launch authorization in addition to settlement. Only an attempt's durable preparation on the bound runner can authorize execution. The coordinator SHALL journal the initial execution deadline and bound attempt before sending launch authorization. The execution lease starts at authorization, not at preparation. For a confirmed live placement it SHALL renew every 15 seconds by default, extending the lease by up to 60 seconds from issue. It SHALL issue no renewal after the attempt timeout, and SHALL cap renewal deadlines at the timeout plus a bounded 30-second stop window. Jobs with declared outputs or scratch directories SHALL use the legacy path. Freeze-ready jobs SHALL use the legacy path and retain their active-time timeout. For reports it SHALL check the placed attempt, runner instance and reported deadline, allowing five seconds for clock error. An accepted, cleaned settlement SHALL keep its ordinary log retention independently of lease expiry.

#### Scenario: Cold image pull fails
- **WHEN** a missing image cannot be pulled before Compose create during placement preparation
- **THEN** the runner cleans the failed preparation without requiring a reboot or execution grant, and the coordinator releases the admission on its cleaned report

#### Scenario: Compose uses inputs outside the placement image allowlist
- **WHEN** the Compose project needs an image input other than an ordinary service image, asks Compose to select a service platform or apply a refresh policy, or uses a project or service setting the placement preflight does not recognize
- **THEN** the coordinator SHALL select legacy start and record the reason, without changing the Compose policy

For Compose v2.40.3 the runner SHALL ensure ordinary service images are local before the in-flight marker and SHALL disable service pulls in fenced create. The following inputs determine placement eligibility:

| Compose input and v2.40.3 source | Route |
| --- | --- |
| Service images ([pull.go:353–383](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/pull.go#L353-L383)) | Default, `missing`, `if_not_present` and `never` are eligible; forced or timed pulls and explicit platforms stay legacy. |
| Long-form image mounts ([pull.go:295–316](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/pull.go#L295-L316)) | Legacy; a mount image can pull independently of the service policy. |
| Build base/stage images and additional contexts ([build.go:283–301](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/build.go#L283-L301), [build.go:493–499](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/build.go#L493-L499)) | Legacy. |
| Imported definitions via `include` or `extends`, including Git and OCI sources ([cmd/compose/compose.go:270–273](https://github.com/docker/compose/blob/v2.40.3/cmd/compose/compose.go#L270-L273), [:366–372](https://github.com/docker/compose/blob/v2.40.3/cmd/compose/compose.go#L366-L372)) | Legacy; imported inputs are not allowlisted. |
| Docker Model Runner models ([create.go:84](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/create.go#L84), [model.go:55–64](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/model.go#L55-L64)) | Legacy; create can download models separately. |
| External networks and volumes ([create.go:89–103](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/create.go#L89-L103), [:1258–1261](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/create.go#L1258-L1261), [:1520–1541](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/create.go#L1520-L1541)) | Legacy; create checks for their existence before container convergence. |
| Configs and secrets ([create.go:1034–1062](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/create.go#L1034-L1062), [:1084–1119](https://github.com/docker/compose/blob/v2.40.3/pkg/compose/create.go#L1084-L1119)) | Legacy; Compose rejects external ones and resolves file mounts during create. Placement does not preflight these inputs. |

Delegated `provider` services and unrecognized project or service settings also stay legacy. The runner SHALL reject resolved builds, image-backed mounts, models and providers before the marker even if asked to prepare directly.

#### Scenario: Compose declares an external resource
- **WHEN** the Compose project declares a config or secret, or declares a volume or network that cannot be established as internal before preparation
- **THEN** the coordinator SHALL use legacy start and record the fallback, so an unsupported or missing resource reports the create failure and releases the admission on the same boot

#### Scenario: Cancellation before delivery of authorization
- **WHEN** the coordinator issued a grant but the bound runner cancelled and cleaned the preparation before it installed the grant
- **THEN** the coordinator records the proven cancellation without requiring an execution deadline; a delayed authorization cannot start that attempt

#### Scenario: Verified stop before execution expiry
- **WHEN** the runner verifies on its local engine that every owned container is absent or stopped with restart disabled before local expiry
- **THEN** it atomically seals the execution lease and records a separate 75-second settlement grant that cannot authorize execution
- **AND** the independent enforcer retains the containers until the grant expires or verification fails; runner cleanup can remove them after saving logs and the terminal snapshot

#### Scenario: Cleaned report after execution expiry
- **WHEN** the verified attempt's cleaned terminal report arrives before the settlement deadline minus the clock error allowance
- **THEN** the coordinator accepts its actual outcome without extending execution or take-back timing

#### Scenario: Launch is refused after downgrade
- **WHEN** a runner loses lease support after discovery but before receiving prepare or launch authorization
- **THEN** the attempt does not run via the legacy start

#### Scenario: Interrupted handoff
- **WHEN** either side restarts or a preparation or launch reply is lost
- **THEN** the saved preparation may be observed without repeating create and an already issued launch authorization may be delivered again without starting twice
- **AND** an abandoned preparation is removed without execution; the coordinator does not release any host-loss CPU hold without cleanup proof from the bound runner

#### Scenario: Take-back uses the last issued grant
- **WHEN** an attempt has not settled by its last issued deadline plus 90 seconds by default, even if the grant was unacknowledged or the coordinator restarted
- **THEN** the coordinator takes back the placement and holds its CPUs until the owning runner proves cleanup; without an applicable fenced rerun policy, it ends `error: host lost`

#### Scenario: Job completes during a partition
- **WHEN** a job finishes in its last lease window but a partition prevents a valid settlement report before expiry
- **THEN** it is taken back after expiry plus grace, without accepting the expired settlement report

#### Scenario: Return after report expiry
- **WHEN** a runner reports an expired or mismatched attempt
- **THEN** its report cannot settle the attempt or replace a host-loss outcome

#### Scenario: Runner does not advertise support
- **WHEN** the coordinator starts a job on an old runner or a runner without a ready enforcer
- **THEN** it uses the legacy `lost_grace` path and does not take the job back early
