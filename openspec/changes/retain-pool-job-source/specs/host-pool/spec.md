## ADDED Requirements

### Requirement: Retain source with pool placement inputs
The pool SHALL retain the recorded project, branch and repository with a job's placement inputs when available. For a forge CI job it SHALL also retain the forge, forge repository, actor, event and ref when known. The forge repository in the placement inputs SHALL keep the polling identity (for example, `repo-<id>` in Forgejo instance scope) until a successful forge API repository lookup. A repository name learned from one-job logs is a display fallback only and SHALL NOT replace the polling identity in the placement inputs.

#### Scenario: A model job resumes
- **WHEN** a resumed model job is queued again
- **THEN** its placement inputs retain the source recorded on the job

#### Scenario: Forge CI metadata arrives asynchronously
- **WHEN** a forge lookup resolves source metadata for a job whose placement inputs are still retained
- **THEN** the pool records that metadata without inventing values for fields still unknown

### Requirement: Apply host accept lists at placement
A pool host entry MAY specify an `accept` table with lists of projects, jobs and kinds, and of repositories, actors, branches and events for forge CI only. A host SHALL be eligible only when each applicable supplied list contains an exact match. An omitted list SHALL impose no restriction; an empty list SHALL match nothing. The coordinator SHALL NOT treat a label, commit author, synthesized job name, or an unknown field as a match. The Forgejo branch rule SHALL use the branch confirmed by the matching run's recorded push payload, not a shortened display ref.

#### Scenario: Forge source is not yet known
- **WHEN** a forge job queues before metadata required by an accept list is known
- **THEN** the host refuses placement until the applicable lists match, and no runner starts the job there in the meantime

#### Scenario: A saved run predates the verified branch field
- **WHEN** a queued Forgejo run was saved before branch verification
- **THEN** the coordinator checks the matching run in the forge API again and does not use the saved display ref as proof of a branch

#### Scenario: An image-readiness host changes its accept list
- **WHEN** a pool config change makes the host holding a direct job's image-readiness pin refuse the job
- **THEN** the job returns to placement without that pin
- **AND** model checkpoint and forge job pins are unchanged

#### Scenario: No host accepts a waiting job
- **WHEN** no host accepts a waiting job
- **THEN** status names the rule refusing placement on each host

#### Scenario: The host entry omits accept
- **WHEN** a host entry has no accept table
- **THEN** its placement rules are unchanged
