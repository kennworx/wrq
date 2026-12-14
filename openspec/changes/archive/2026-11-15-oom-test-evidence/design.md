## Decision

Use #75's test-only route. Docker can permanently omit OOMKilled and its OOM event
(#47); sampled memory usage cannot establish a kill. CI runs with the daemon socket
but without sibling containers' host cgroups, so no additional reliable source is
available within that boundary.

Share a live labelled cgroup probe between the single memory-kill test and the
concurrent kernel-evidence test. Search the same exact full-ID, Docker and Podman
cgroup names as the observer, independently of PID namespaces. Verify the detector
against nested filesystem fixtures, unrelated names and missing files.

Inspect the memory-killed container before settlement removes it, then read its
retained full-ID evidence. Only the known memory-exhaustion fixture may accept
Failed(137) without a source and with Docker's flag false. Readable cgroups, a positive
Docker flag and retained evidence still require Oom. Existing explicit exit-137
checks stay strict. No runner code or exit codes change.
