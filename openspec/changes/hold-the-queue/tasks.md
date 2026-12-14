## 1. The hold, the control and the CLI (issue #338, step 1)

- [x] 1.1 Test the hold in the ledger, the pool and the coordinator (restart included), over HTTP and in a Docker-backed CLI run.
- [x] 1.2 Add the hold to `Ledger` and `Pool`, the verbs `queue-hold` and `queue-release`, the HTTP routes and `wrq queue`.
- [x] 1.3 Document in `docs/pve-operator.md` how to hold the queue before a restart.
- [x] 1.4 Run the gate and strict OpenSpec validation; self-review.

## 2. The page (issue #338, step 2)

- [x] 2.1 Test the waiting reason (ledger, pool, status), the status route and the page (button, confirmation, banner, waiting reasons, Hosts mark).
- [x] 2.2 Say "queue held" first in `waiting_reason`, carry the hold in `GET /api/status`, add the button, banner and marks to the page.
- [x] 2.3 Document the button in `docs/pve-operator.md` and `API.md`; run the gate and strict OpenSpec validation; self-review.

## 3. The drain view and the docs (issue #338, step 3)

- [x] 3.1 Test the drain (running time against cap, frozen and queued left out, resumed model checks, longest first), the `queue-status` verb, `GET /api/queue`, `wrq queue status` and the banner.
- [x] 3.2 Add `DrainView`, the verb and the route, `wrq queue status` and the banner's drain.
- [x] 3.3 Document in `docs/pve-operator.md`, `API.md` and the glossary; run the gate and strict OpenSpec validation; self-review.
