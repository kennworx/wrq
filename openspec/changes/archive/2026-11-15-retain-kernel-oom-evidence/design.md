## Decision

Following the Coordinator's decision on #47, accept Docker OOMKilled OR a positive per-container
cgroup v2 memory.events oom_kill counter. Exit 137 alone supplies no OOM evidence; saved timeout
and cancel reasons keep their current precedence and exit codes remain 137/124/130/70.

Create Compose containers before starting them. Register their labelled full IDs with a thread
owned by the runner before start. Search the readable cgroup hierarchy for exact full-ID,
docker-<id>.scope and libpod-<id>.scope directory names, including rootless user subtrees. Once
found, sample memory.events every 2 ms until evidence is positive or the attempt ends. Write a
positive counter to attempt-directory/oom/<full-id> and sync it before exposing it to settlement.
Stage each snapshot in a unique temporary file in oom, sync the attempt directory and the complete
file, then atomically rename to the full-ID path and sync the evidence directory. A failed
publication removes its final path; incomplete staging files are never read. Readers also sync
the evidence directory before accepting a positive snapshot, completing publication after a
crash between rename and directory sync or if removal after a failed directory sync fails.
Poll combines retained evidence with inspect facts; recovery registers current containers and
reads the same retained files. Cleanup unregisters the attempt; retention removes the directory.
Dropping the runner stops and joins the observer. The observer only reads cgroups.

This is best-effort, Linux-only and requires no extra privilege, mount or runtime change. Other
hosts, inaccessible namespaces (Docker Desktop), missing cgroup v2 files, unrecognized paths,
failed observer creation, missed short-lived cgroups, runner outages and failed/interrupted
evidence writes supply no extra evidence; Docker-only settlement remains available. Malformed
or zero counters do not imply OOM. No memory-usage or exit-code heuristic is used.

## Verification

Prove retained-evidence settlement fails before implementation. Exercise sidecars, restart,
removed cgroups, inaccessible/malformed/zero evidence and stop precedence. Run labelled concurrent
Docker memory kills and plain exit 137, then clippy, the project gate and format.
F1 additionally injects file/directory sync failures after positive bytes are written, checks
failed rename and interrupted positive-prefix staging, and verifies observation/recovery ignore
them until a successful publication. Repeat the reviewer's real fsync EIO reproducer.
