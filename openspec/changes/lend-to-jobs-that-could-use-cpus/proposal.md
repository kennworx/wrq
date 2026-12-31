## Why

On 2026-11-18 four TLA-affined CPUs sat idle on the job host while two `gate` jobs waited with "home CPUs;
lending blocked by the other side's queue". Every queued Quint job waited for memory, not CPUs, so
none could have used the idle CPUs ([#296](https://github.com/martynovs/wrq/issues/296)). The ledger
counted any waiting job of the owning side as a reason not to lend.

## What Changes

- A waiting job of the owning side blocks lending its idle CPUs only when it fits the memory free
  now, so that only CPUs stand between it and a start. A job that waits for memory, disk space or a
  hold does not block a loan.
- A waiting reason says what is true: `memory (45 GiB needed, 14 GiB free)`, and for a job blocked
  by lending, which job of the other side would use the CPUs.
- `Ledger::waiting_reason` returns an owned `String`.

## Capabilities

### Modified Capabilities

- `ledger`: the lending rule and the waiting reasons.

## Impact

`DESIGN.md` section 4 and the glossary entry for home CPUs. The `waiting_for` text of
`GET /api/hosts` and of job progress changes for the memory and lending reasons; the Hosts page
shows the text it is given.
