## ADDED Requirements

### Requirement: Estimate of the remaining time of a TLA check
The TLA kind's `estimate` SHALL be a pure function of a run's level series. Heartbeat, resume and
memory markers and records that repeat a depth SHALL be ignored. It SHALL measure the pace of the
queue over a recent window of at least four levels and six progress resolutions of running time
(the whole series when it is shorter), and give the remaining running time as the queue divided by
its shrinkage per millisecond over that window. It SHALL carry a confidence flag, `coarse` when any
sample in the window comes from an engine that prints progress less often than tlx's ten seconds,
otherwise `firm`. It SHALL give no estimate, and a message saying why, when the series has fewer
than six levels or fewer than two samples, when the queue did not shrink over the window, and when
no running time passed over it.

#### Scenario: A search past its widest level
- **WHEN** the queue has been shrinking for several levels
- **THEN** the estimate is the queue divided by its shrinkage per millisecond over the window, `firm` for tlx

#### Scenario: Too few levels
- **WHEN** the series holds fewer than six levels
- **THEN** no estimate is given and the message says too few levels were searched

#### Scenario: The queue keeps growing
- **WHEN** the queue did not shrink over the window
- **THEN** no estimate is given and the message says the queue is still growing

#### Scenario: TLC progress
- **WHEN** the window holds once-a-minute progress records
- **THEN** the estimate is flagged `coarse`
