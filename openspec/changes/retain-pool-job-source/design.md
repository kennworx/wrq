## Design

Store a projection of the coordinator's job source on the core pool record, without the worktree or submitter labels. Use the recorded source for resume. For a forge job use the polling scope's repository identity until the forge resolves it; keep absent run metadata absent. Update the placement inputs for both waiting jobs and starts retained for retry. Older pool records can still be read without a source.

Apply accept lists at host placement, not structural intake. That keeps the queue and asynchronous forge lookup working even while every host refuses a job; the runner never starts a denied job. Reuse the same check for eligibility and the reason shown in status. The match is exact and conjunctive across applicable fields. An absent field imposes no restriction; a configured field requires a known matching value.

Forgejo's display ref shortens both branch and tag refs. Store a distinct verified branch only when the matching run's push payload supplies a full branch ref consistent with the display ref. Do not use submitter labels, the synthetic CI name, or the repository name from one-job logs as permission. The policy type is independent of pool config parsing so later peer config can reuse it.
