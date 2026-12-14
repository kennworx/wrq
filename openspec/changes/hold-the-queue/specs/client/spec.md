## ADDED Requirements

### Requirement: Queue hold commands

The client SHALL implement `wrq queue hold [--reason TEXT]` and `wrq queue release`, which take no
host and print the hold now in force (its time, its age and its reason) or `queue released`. While the
queue is held, `wrq status` SHALL say so on stderr with since when and why.

#### Scenario: Status shows the hold
- **WHEN** the queue was held with a reason
- **THEN** `wrq status` says the queue is held, since when, and gives the reason

### Requirement: Queue status shows the drain

`wrq queue status` SHALL say whether the queue is held (as `wrq queue hold` does, or `queue not held`)
and, on the following lines, what a restart waits for: the number of running jobs and the longest time
any has left against its cap (`the hosts are idle within TIME`), then each running job with its id,
name and host, how long it has run, its cap and the time left, or `nothing is running: a restart loses
no job`.

#### Scenario: Two jobs run under a hold
- **WHEN** the queue is held and two jobs run
- **THEN** `wrq queue status` prints the hold, the count with the time until idle, and one line per job with its time left
