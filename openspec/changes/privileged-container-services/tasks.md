## 1. Privileged service policy

- [x] 1.1 Add failing unit tests for per-service declarations, default-off host policy, all consent combinations and status.
- [x] 1.2 Follow Compose privilege through extends and validate started services at submission.
- [x] 1.3 Preserve privileged service names in durable/public status and keep generated resource limits.
- [x] 1.4 Document declarations, host policy and limits; keep it disabled on the job host.
- [x] 1.5 Run focused unit tests, clippy, the push gate, formatting and strict OpenSpec validation; self-review.

## 2. Review fixes

- [x] 2.1 Reproduce interpolated inheritance with a benign literal filename and a privileged resolved filename; see the new tests fail.
- [x] 2.2 Refuse variables and escaped dollars in raw inheritance selectors before path normalization; document the supported form.
- [x] 2.3 Start the privilege declaration requirement with an explicit SHALL obligation.
- [x] 2.4 Run focused tests, clippy, the gate, formatting and strict validation; update evidence and reply to both threads.

Validation: 11 focused privilege tests passed after the two new regressions failed
on the previous behavior. `just ci gate` passed all 387 selected tests (three
existing skipped), CRAP, the 90% per-function coverage floor and docs. A prior
run's stopped-container stats failure passed its isolated retry; no stats source
was changed. Self-review found no major issue. The first normative line now
contains SHALL. The change
passes strict validation with OpenSpec 1.17.0 and 2.0.0. Full strict validation on
main 81254e2 reports 14 passed and three unchanged main-spec failures: web-preview
and forgejo-poller Purpose placeholders, and quint-execution's first requirement
over 500 characters. These were reported to the Coordinator. The #84 database
example and Docker-backed proof remain step 2.
