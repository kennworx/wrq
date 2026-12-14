## Decisions

Keep the existing inspection format so retention sees the same image labels, tags, digests, sizes and identities. Inspect at most 128 references per call. Split a group on a not-found response and skip a missing reference only after an individual inspection confirms it; propagate other errors.

Start image recording on a separate thread after publishing readiness. Only the service loop updates the startup report, keeping `service up` visible alongside recording progress and elapsed time. Retention continues to require complete version records.
