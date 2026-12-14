## Why

On 2026-11-21 the Hosts page showed two running 8-CPU Quint jobs holding their CPUs in scattered
pieces (`6-9, 16, 19-20, 22` and `4-5, 10-15`), each piece repeating "8 CPUs 30.0 GiB", so it read as
five jobs holding 40 CPUs ([#414](https://git.pve.local/sergey/wrq/issues/414)). A model checker
whose workers sit in different caches loses speed. The ledger already preferred one contiguous run,
but with no run big enough it took the largest runs whole and cut the last one from its start, using
more runs than needed. The owner then decided that TLA and Quint run on dedicated cores and tests
share the general cores as a pool ([#416](https://git.pve.local/sergey/wrq/issues/416)), so this
change is limited to the TLA set: test placement and lending stay as they are.

## What Changes

- A TLA or Quint job's home CPUs are one run of consecutive ids when a free run holds it (the
  shortest such run, lowest ids on a tie). With none, it takes the largest runs whole until what is
  left fits one of the other runs, and takes that remainder from the run that fits it best: no more
  runs than needed.
- The Hosts page keeps its CPU-ordered rows. A job on several rows shows "N CPUs here" on each row
  and "of 8 CPUs 30.0 GiB, ids 6–9, 16, 19–20, 22" on its first; a job whose ids are not one run
  of consecutive ids gets a "split" badge.
- A running job keeps its ids; only new admissions pick better.

## Capabilities

### Modified Capabilities

- `ledger`: the pinning rule for TLA and Quint jobs.
- `web-queue`: the Hosts page's rows.

## Impact

`DESIGN.md` section 4 and the glossary (**Split job**). No API change: the page reads `cpus` of
`GET /api/hosts` as before.
