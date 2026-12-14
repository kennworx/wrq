## ADDED Requirements

### Requirement: Hold and release the whole queue

The coordinator SHALL accept the verbs `queue-hold` (with an optional reason) and `queue-release`,
and the HTTP side SHALL offer `POST /api/queue/hold` (with an optional JSON body `{"reason": TEXT}`)
and `POST /api/queue/release`, answering `{"queue_hold": null | {"since_ms", "reason"}}`. Holding a
held queue SHALL keep the first hold's time and reason, and releasing a queue that is not held SHALL
not fail. The decision SHALL commit before the reply and SHALL survive a restart. The replies to `ls`
and `status` SHALL carry the hold in force, if any.

#### Scenario: The page and the CLI do the same
- **WHEN** the queue is held over HTTP
- **THEN** the CLI's `ls` reply carries the same hold, and a release over HTTP ends it

### Requirement: The drain of the queue

The coordinator SHALL accept the verb `queue-status` and the HTTP side SHALL offer `GET /api/queue`,
answering the hold in force (or null) and `drain`: the running jobs, not the frozen ones, each with
`id`, `name`, `host`, `running_s`, `cap_s` and `left_s` (the cap less the running time, zero when past
it), the one with the most time left first, and `idle_in_s`, the most any has left (zero when none
runs). A container job's cap SHALL be its declared timeout and a model check's its time cap, and a
model check's running time SHALL include its earlier attempts. `queue-status` SHALL be a read: it
changes nothing, saves no state and copies none, because the page polls it while the queue is held.

#### Scenario: A resumed model check
- **WHEN** a model check with 10 minutes of earlier running time has run 2 minutes of its 20-minute cap
- **THEN** it is listed with `running_s` 720, `cap_s` 1200 and `left_s` 480

### Requirement: The status route and the waiting reason carry the hold

`GET /api/status` SHALL answer `queue_hold` beside `recovering`: the hold in force, or null. While
the queue is held, the reason a queued job waits for (`waiting_for` of a host's waiting list, the
job's progress) SHALL be "queue held", ahead of any other, and a pool SHALL give it once, not once per
host.

#### Scenario: Status while held
- **WHEN** the queue is held, also while the start is still recovering
- **THEN** `GET /api/status` carries the hold's time and reason, and a queued job's `waiting_for` is "queue held"
