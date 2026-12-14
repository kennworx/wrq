## 1. Reservation and refusal (#341, step a, !349)

- [x] Tests: `ledger_tests.rs`, `resume_tests.rs`.
- [x] `Demand::Checkpointed` in the ledger; `resume.rs` asks for the checkpoint's CPUs and refuses another size.

## 2. Notes, display and docs (#341, steps b and c)

- [x] Tests: `http_views_tests.rs`, `progress_tests.rs`, `client_tests.rs`, `ui/tests/workers.test.tsx`.
- [x] `workers` and `checkpoint_workers` in the job view, `progress.workers` in `status`, the notes in `client.rs`, the page and the resume form.
- [x] `DESIGN.md`, `GLOSSARY.md`, `API.md`; strict OpenSpec validation.
