## ADDED Requirements

### Requirement: Runner-side placement lease acceptance

A pool runner SHALL advertise placement lease support only while a continuous independent expiry enforcer is ready on its own engine. A start with a grant SHALL use a distinct fail-closed entry, bind to the addressed host and runner instance, and persist the grant by attempt identity before workload execution. Leased starts SHALL refuse non-initial attempt numbers unless the coordinator designates them as fenced-loss successors. They SHALL refuse builds in the resolved Compose configuration and disable inline builds at creation. Renewal SHALL NOT create a placement, shorten its held deadline, or extend an expired or sealed grant.

#### Scenario: The enforcer becomes unavailable before start

- **WHEN** a leased start reaches an older runner or a runner without a ready enforcer on its engine
- **THEN** the request is refused without starting the workload under a legacy path

#### Scenario: A grant arrives for a still-live placement

- **WHEN** the runner receives a newer renewal for the same live attempt and runner instance
- **THEN** it durably extends the deadline before naming that deadline in the reply

### Requirement: Local placement expiry fences launch and reports

The runner SHALL check the local lease after container creation and before starting a workload, using a start operation that cannot create containers. It SHALL withhold attempt reports after local expiry, including across runner restart. An attempt report on a live lease SHALL name the held deadline.

#### Scenario: Expiry races delayed creation

- **WHEN** a create returns after the independent enforcer seals the expired lease and records stop proof
- **THEN** the runner does not start the newly created containers

#### Scenario: A runner returns after its deadline

- **WHEN** the restarted runner is asked for a report on an expired placement
- **THEN** it sends no attempt report or cleanup proof for that request
