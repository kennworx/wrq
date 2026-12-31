## Why

On 2026-11-17 and 18 the owner could not restart the runner for hours because the queue kept the job host
busy, and cancelled jobs by hand to get quiet ([#338](https://github.com/martynovs/wrq/issues/338)).
Only a single queued job can be held today; twenty cannot, and a job submitted afterwards starts.

## What Changes

- One switch holds the whole queue, on every host. While it is held nothing new starts; running,
  frozen and paused jobs are untouched, nothing is cancelled, queued jobs keep their order and a job
  submitted meanwhile is accepted and queued.
- The hold is in the coordinator's stored state, so it survives a restart of any runner and of the
  coordinator, a host that joins or comes back, and `wrq reload`.
- `wrq queue hold [--reason TEXT]` and `wrq queue release` (no host argument); `wrq status` says
  that the queue is held, since when and why. The HTTP API has `POST /api/queue/hold` and
  `POST /api/queue/release`.
- The page has a Hold the queue / Release the queue button in the header (asking first on hold, one
  click to release), a banner on every page with since-when, the counts and the reason, "queue held"
  first among a queued job's waiting reasons, and a mark on every host of the Hosts page. `GET
  /api/status` carries the hold.
- The drain view (step 3): `wrq queue status` and the banner say when the hosts are idle at the
  latest and show each running job with its time left against its cap, so the owner knows when a
  restart is safe. `GET /api/queue` and the verb `queue-status` carry it.
- Steps of #338: 1 the hold, the control and the CLI; 2 the page; 3 the drain view and the docs.

## Capabilities

### Modified Capabilities

- `ledger`: a held queue admits nothing.
- `host-pool`: a held queue places nothing on any host.
- `coordinator-api`: the verbs `queue-hold` and `queue-release`, their HTTP routes, and the hold in
  the `ls` and `status` replies, the verb `queue-status` and `GET /api/queue` (the hold and the drain).
- `client`: `wrq queue hold|release|status`, and `status` says the queue is held.
- `web-queue`: the button, the confirmation, the banner and the waiting reason.

## Impact

`Ledger` and `Pool` store an optional hold (new fields, defaulted, so older snapshots load).
`Response` gains an optional `queue_hold`; `GET /api/status` gains `queue_hold`; two new verbs, so no protocol bump (an older coordinator
refuses them as an unknown verb).
