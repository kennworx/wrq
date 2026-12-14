## Context

See proposal.md. The rules come from tickets 13 (slots), 25 (core types) and 14 (sizes); `DESIGN.md`
section 4 summarises them. tlcq's admission code is not available to read in this checkout, so the
shape (functions over a state value) follows the ticket and the rules are written from the decisions.

## Goals / Non-Goals

**Goals:** every rule of section 4 testable without containers; the ledger cannot admit past the
host's CPUs or memory, whatever the sequence of calls.

**Non-Goals:** persistence (the storage trait comes later), choosing among hosts, the job file, time
(the time cap is read and kept but enforced by the runner), the TLA start-size choice.

## Decisions

- **A `Ledger` value with methods that take `&mut self`**, rather than free functions over a
  borrowed state: the state is plain data (`Clone`, `PartialEq`), a method is a function of it, and
  a test or a later storage layer can copy it. No clock: first in first out is a submission counter.
- **A TLA job's size is resolved at admission, not at submission**, so a reload applies to the jobs
  admitted afterwards (ticket 13). A container job's declared CPUs and memory never change.
- **Skip-ahead is "strictly fewer CPUs than every blocked job ahead of it in its class"**, tracked as
  the smallest blocked demand per class while walking the queue in order. A job of equal size does not
  skip: it would have the same CPU demand as the blocked one, and FIFO says the earlier goes first.
  The class is the side of the host a kind is home on (container: general; TLA and Quint: TLA).
- **Lending is decided per job, per pass:** a job takes its home CPUs first and borrows only the
  shortfall, only if it may borrow and the other side has no waiting job at that moment. Waiting
  means queued, blocked or not: a big TLA job that waits for CPUs keeps its idle CPUs from tests.
- **A job that could never fit** (more CPUs than its side plus what it may borrow, or more memory
  than usable) is refused at submission instead of waiting forever. A later reload may still make a
  queued job unsatisfiable; it then waits until a reload makes it fit or it is withdrawn.
- **CPU choice** takes one contiguous run, the shortest that is long enough (so longer runs stay
  whole), else the longest runs first. No hardware knowledge beyond adjacent ids.
- **Memory and durations are written with units** (`20GiB`, `30m`), whole numbers only.
- **Kinds default their priority** by constants (container 100, TLA and Quint 50); Forgejo CI's
  higher fixed priority is set by the CI task as an explicit priority.

## Risks / Trade-offs

- [A waiting job that is blocked on memory still stops the other side lending] → conservative on
  purpose; the owner's job will start as soon as memory frees.
- [A reload that removes CPUs a running job holds] → the job keeps them, and nothing else is
  admitted onto them until it ends, because busy ids are taken from the running jobs.
