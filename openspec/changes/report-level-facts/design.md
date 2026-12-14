## Decisions

The coordinator owns the series database and its per-run cap. A runner reports
immutable sequence numbers scoped to an attempt, using the existing Attempt
envelope transported by runner verbs. Retransmission is safe because Store append
deduplicates the attempt id and sequence before merging rows.

The supervisor's durable append-only JSON-lines file is a transport spool, not a
second database. Readers accept complete lines from live copies and retain them
before container cleanup. A partial trailing line is never a fact. Coordinator
observations rebuild the public series from stored records. Checkpoint files do
not carry a series database; the coordinator supplies the existing resume baseline.

Protocol 4 accepts 3; protocol 2 is refused with the existing update diagnostic.
The #61 branch transports Attempt already, so it needs no separate wire record.

## Verification

Fake facts cover persistence, retransmission, ordering, cap merging and storage
fault retry. Runner tests cover complete/partial spool lines. A Docker fake engine
checks that supervisor output reaches coordinator SQLite, including final replay.
