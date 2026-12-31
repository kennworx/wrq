# Attempt identities and ledger ownership

A job keeps its ID across retries. An **attempt** is one execution of that job. Its ID distinguishes a new execution from a repeated request about the old one.

## Starting an attempt

#### `jobs.admission-record`

Before asking a runner to start an attempt, the pool manager saves its identity, host and resource reservation. A transport failure alone cannot release that reservation.

#### `jobs.start-number`

Each runner numbers accepted starts in increasing order. A repeated request for the same attempt keeps its number, and retiring attempts never resets the counter.

#### `jobs.start-replay`

After a lost start reply, the runner recovers the recorded attempt instead of launching it twice. Once the runner closes that start, it refuses late start requests even after restart.

#### `jobs.stale-report`

When the manager requeues a job under a new attempt ID, a late reply for the previous ID cannot change the new attempt's state or outcome.

#### `jobs.attempt-facts`

The manager rejects progress facts for a different attempt and reports the mismatch as a job fault.

## Reservations and cleanup

#### `jobs.ledger-ownership`

The manager never forgets an ended job while it still owns a running reservation in the ledger.

#### `jobs.cleanup-hold`

The manager records an attempt's exit before cleanup finishes but keeps the reservation, even across a restart, until the runner confirms cleanup.

#### `jobs.reservation-recovery`

On restart, the manager removes reservations with no live owner. It preserves those for active jobs, outstanding cleanup holds, peer claims and retired placements.

#### `jobs.cleanup-ownership`

An attempt's cleanup removes only containers, networks and nonpersistent volumes labelled for that attempt, host and runner instance.

## Further reading

See [State and Restarts](../operating/state-and-restarts.md) for what happens to running containers, checkpoints and logs during recovery.
