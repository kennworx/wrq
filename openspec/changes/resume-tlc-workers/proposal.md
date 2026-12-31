## Why

#341: a Quint job paused at small (4 CPUs) and resumed at big ran TLC with 4 workers on 12 held CPUs for hours. On the job host's pinned TLC a checkpoint recovers only with the threads that wrote it: more are refused at start, fewer finish with exit 0 and a wrong distinct-state count (facts in the issue). tlx takes any count. So the runner's `-workers` from the checkpoint was right, and the waste was the reservation, the notes that advised a bigger size, and nothing showing the workers.

## What Changes

- The ledger holds a TLC resume at its checkpoint's CPUs, with the size's memory and cap; a `--size` with another CPU count is refused in words (!349).
- The pause and OOM notes of a TLC job with a checkpoint advise `--timeout` and `--memory`, not `--size`, and every resume note says how many workers the resumed run uses.
- The job API, page and `wrq status` show the engine's workers against the CPUs ("workers 4 of 12 CPUs"); a queued TLC resume shows the checkpoint's CPUs; the page's resume form offers no size for a TLC checkpoint and says why.
- `DESIGN.md` says what a resume keeps from the checkpoint and what it takes from the size.

## Capabilities

### Modified Capabilities

- `tla-execution`: what a resume keeps and takes.
- `ledger`: a TLC resume's CPUs.
- `client`: the pause and OOM notes, workers in `status`.
- `web-queue`: workers on the job page and in the resume form.

## Impact

`wrq-core` (`ledger.rs`), `wrq-coordinator` (`resume.rs`, `http_views.rs`, `progress.rs`, `model.rs`, `API.md`), `wrq-cli` (`client.rs`), `ui/src` (`api.ts`, `JobPage.tsx`, `JobControls.tsx`), `DESIGN.md`, `GLOSSARY.md`. Replies gain an optional `progress.workers` (status) and `checkpoint_workers` (every job a reply carries, read by the notes because replies drop the job file); job records are unchanged.
