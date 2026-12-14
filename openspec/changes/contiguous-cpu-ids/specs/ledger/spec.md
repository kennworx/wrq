## MODIFIED Requirements

### Requirement: Every job is pinned to its own CPUs

An admitted job SHALL hold concrete CPU ids from the config's lists, and no CPU SHALL be held by two
jobs. Contiguous ids SHALL be preferred. A TLA or Quint job's home CPUs SHALL be one run of
consecutive ids whenever a free run holds it: the shortest such run, the lowest ids on a tie. When no
single run is big enough it SHALL take the largest runs whole until the rest fits one of the other
runs, and take the rest from the shortest run that holds it, so it uses no more runs than needed. A
running job SHALL keep the ids it was admitted with.

#### Scenario: A contiguous run is chosen

- **WHEN** ids 0 to 1 and 4 to 7 are free and a 4-CPU job is admitted
- **THEN** it holds 4, 5, 6 and 7

#### Scenario: Without a run of its size the largest runs are taken

- **WHEN** TLA ids 4 to 5 and 10 to 15 are free and an 8-CPU TLA job is admitted
- **THEN** it holds 4, 5 and 10 to 15; with 4 to 5 and 8 to 15 free it holds 8 to 15

#### Scenario: The rest comes from the run that fits it

- **WHEN** the free TLA runs are 0 to 2, 5 to 6 and 9, and a job needs 4 CPUs
- **THEN** it holds 0, 1, 2 and 9
