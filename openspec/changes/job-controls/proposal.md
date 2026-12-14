## Why

#199, step 1 of 3 of #68 (the page's job controls). The page needs freeze, unfreeze, hold and
release, and pause at the next checkpoint, behind the same operations the CLI uses. Only cancel and
priority exist. No UI in this step.

## What Changes

- **Ledger and pool.** A waiting job can be held: it stays queued and admission skips it until it is
  released, and it no longer blocks lending. A running job can be frozen: its CPU ids are free at
  once, its memory stays counted; an unfreeze takes the same CPU ids again as soon as all are free.
- **Runner.** `set_frozen` (`docker pause` / `unpause` on the attempt's containers) and
  `request_pause` (a file the supervisor treats as a cap already reached, so the attempt ends
  `paused` at its next checkpoint). Both are idempotent; a stop runs paused containers first.
  `wrq vm` gains `runner-freeze`, `runner-unfreeze` and `runner-pause` for a pool.
- **Coordinator.** The verbs `pause`, `freeze`, `unfreeze`, `hold` and `release` (with the protocol
  version, as every verb). They commit the decision and the ledger change, and the service drives
  the runner from what the job wants against what the runner last reported, so a restart repeats a
  call rather than losing it. TLA and Quint jobs accept them; a container job answers with an
  explicit refusal. `status`, `ls` and `--json` show a frozen or held job.
- **HTTP.** `POST /api/jobs/:id/{pause,resume,freeze,unfreeze,hold,release}`; resume takes the
  overrides of `wrq tla resume` as a JSON body, hold takes a reason.
- **CLI.** `wrq tla pause|freeze|unfreeze|hold|release ID`.

## Impact

`wrq-core` (ledger, pool), `wrq-runner`, `wrq-coordinator`, `wrq-cli`. The job record gains defaulted
`held`, `frozen` and `pause_requested`, the request an optional `reason`, and the attempt `frozen`
and `pause_requested`; no protocol bump. A runner older than the coordinator answers the new runner
verbs with `unknown runner verb`.
