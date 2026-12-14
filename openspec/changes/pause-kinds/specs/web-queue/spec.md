## ADDED Requirements

### Requirement: Paused and At its cap cards
The front page SHALL show a Frozen card of the frozen jobs, an At its cap card of the jobs paused with the kind `cap`, and a Paused card of every other paused job (the kinds `requested`, `interrupted` and `resume_failed`, and a job whose record holds no kind), each with its count, the job cell and the row's controls, each hidden when empty. They replace the Frozen and paused card, and the cards SHALL be in the order Running, Frozen, At its cap, Paused, Queue. A paused job's badge SHALL say why: `paused`, `at its cap`, `interrupted` or `resume failed`, with the text of the pause under it. The At its cap card SHALL say that it needs a decision, and each row SHALL show the cap it stopped at, the running time it used, its size, the probe's verdict and the estimate. The top bar SHALL count only the jobs At its cap, as "N need a decision", and show nothing when there are none.

#### Scenario: Two lists
- **WHEN** one job is paused by the owner, one stopped at its cap and one interrupted by a host restart
- **THEN** the Paused card lists the first and the third, the At its cap card lists the second, and the top bar says "1 needs a decision"

### Requirement: Resume of a cap stop
The resume form of a job stopped at its cap SHALL be filled in with the suggestion: the next size up, or, when the size is the biggest or a TLC checkpoint fixes the CPUs (so no size is offered), a time cap of twice the cap. A job paused for any other reason SHALL resume as it is until the form is changed.

#### Scenario: A TLC cap stop
- **WHEN** a TLC job stopped at its 30 minute cap
- **THEN** the form offers no size and holds a timeout of 60 minutes
