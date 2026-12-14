# Tasks
- [x] Test both kinds through `expand_*` and `exec` with one fake engine: series, cap pause and report, resume.
- [x] Record heartbeat rows while Quint prepares.
- [x] Pin a resubmitted Quint job to its host.
- [x] Read a Quint job's size from its host's ledger on the page, in the code a TLA job uses.
- [x] A Quint job in the page tests and the preview fixture, equal to a TLA job; no page code keyed on the kind.
- [x] The Docker test with a `slow`-style Quint model: rows while it runs, a probe at its pause, a resume that continues the series.
