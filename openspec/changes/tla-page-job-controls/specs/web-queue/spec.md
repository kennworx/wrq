## ADDED Requirements

### Requirement: Job controls
The job page SHALL offer the controls that apply to the job's kind and state, calling the
coordinator's HTTP verbs. Every active job SHALL offer cancel and a priority form, the form
enabled only while the job is queued or held. A paused TLA or Quint job SHALL offer cancel too,
which discards its checkpoint. A TLA or Quint job SHALL also offer pause and freeze
while running, unfreeze while frozen, hold (with an optional reason) while queued, release while
held, and, once paused, a resume form for a new size, timeout and memory that sends only the
fields filled in. A container job SHALL offer only cancel and the priority form. Cancel, pause and
freeze SHALL ask for confirmation in the page and send nothing until it is given. A control the
server refuses SHALL show the server's message, and the page SHALL re-read the job after every call.

#### Scenario: A container job
- **WHEN** a user opens the page of a running container job
- **THEN** it offers cancel and a priority form that is off, and no TLA control

#### Scenario: A TLA job in each state
- **WHEN** a user opens the page of a running, frozen, queued, held or paused TLA job
- **THEN** it offers pause and freeze, unfreeze, hold, release or the resume form respectively, besides cancel and priority where they apply

#### Scenario: A paused job
- **WHEN** a user opens the page of a paused TLA job
- **THEN** it offers cancel (with confirmation) and the resume form

#### Scenario: A destructive control
- **WHEN** a user presses cancel, pause or freeze
- **THEN** the page asks for confirmation, and sends the verb only when it is confirmed

#### Scenario: The resume form
- **WHEN** a user fills in a size, a timeout in minutes and a memory in GiB and resumes
- **THEN** the page sends the size, the timeout in seconds and the memory in MiB
