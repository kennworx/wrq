# Model-checking image (TLA+ and Quint)

`just model-check-image [jars-directory]` builds `ghcr.io/martynovs/wrq-model-check:<model-check-image-tag>`
on the machine's wrq Docker context (`wrq config show`, default `pve`), using the same classic Docker builder,
CPU cap and memory cap as `just ci image`. Multi-arch images (`linux/amd64` and `linux/arm64`) are also
published to GHCR (`ghcr.io/martynovs/wrq-model-check`) by `.github/workflows/publish-image.yml`, so hosts
pull them automatically on demand (`pull_policy: missing`). For local builds, it takes jars from the supplied
directory, `WRQ_JARS`, or `~/.local/share/wrq/jars` (in that order). Each file must match `jars.sha256`
before the build. On a new host, copy the jars once from a host with the image,
for example (replace `pve` and `1` with that host's context and image tag):

```sh
mkdir -p ~/.local/share/wrq/jars
docker --context pve run --rm --entrypoint cat ghcr.io/martynovs/wrq-model-check:1 /opt/wrq/jars/tla2tools.jar > ~/.local/share/wrq/jars/tla2tools.jar
docker --context pve run --rm --entrypoint cat ghcr.io/martynovs/wrq-model-check:1 /opt/wrq/jars/CommunityModules-deps.jar > ~/.local/share/wrq/jars/CommunityModules-deps.jar
```

The image contains Java 25, gcc, the pinned
tlx revision, Node, Quint, Apalache, and a `wrq` binary. A runner on Linux copies its own `wrq` over that binary in
every TLA and Quint job's container before the job starts, so the supervisor always runs the
runner's code, whatever image tag the job uses. An existing
image tag is refused; increment
`model-check-image-tag` whenever the image's source or pins change. To update a pin,
place the new jar in the local directory, change its hash in `jars.sha256`,
bump the image tag, and restart the runner: `just runner-up` writes the host engine
identity below from the pins (`bash just/scripts/engine-identity.sh` prints it).
tlx is currently pinned to the `martynovs/tlx` fork (v0.3.1 plus a fix for exponential lowering on shared LET chains) until upstream has the fix.

`just runner-up` enables the installed engines in the host config, so capabilities and
content ids name the image's actual engines; for the current pins it writes:

```toml
[tla]
tlx_rev = "c1dbf6756ba34f3a3d07aa54b8e825a1335c8971"
jar_version = "75266a897ba31ddd1a53a7213c2e62b518cb0f73bf609390e130282d48e9276a"
```

The jar version is `wrq_core::jar_version`: a SHA-256 of the ordered jar names
and hashes, rather than a release label. `wrq exec` verifies the installed
identity before starting the engine. Update the checksums, host identities and
image revision together when updating an engine.

TLA admission uses the existing ledger. Expansion uses its assigned CPU ids and
memory, and the selected size's time cap, replaced by an explicit configuration
or job timeout. The ordinary compose override supplies hard limits and CPU pinning.
Inputs are copied into the created container before starting it; no job-tree
bind mount or per-job image is needed. tlx's `-workers` and `-maxmem` match the
admission. TLC uses the CPU count and a heap of 70% of the memory limit, leaving
room for the JVM. Both engines get `-checkpoint` from the running time cap: a fifth
of it, in whole minutes, at least one and at most ten (small 1, medium 6, big 10), so a
job has several checkpoints before its cap. A checkpoint pauses the run while it writes, so
a big state space is not checkpointed more often than every ten minutes. The interval
does not enter the content id: it changes when the engine saves, never what it finds. wrq
keeps tlx's `-progress` but no longer passes `-stats`, which adds profiling overhead.

For tlx, a TLA job can set `autosymmetry = false` to pass `-noautosymmetry`. The default is
`true`; a configuration table such as `{ name = "Log.cfg", autosymmetry = false }` overrides
the job. TLC refuses an effective `false`. A runner that would use the supervisor baked into the
image (as on macOS) refuses to start with `false` rather than risk ignoring it. The setting does not
change the content id: submitting the same model can reuse its earlier result.

Before adding the key to project job files, upgrade the submitting clients, coordinator and
runners. Old clients reject the key anywhere in the file, even when submitting another job.
The coordinator retains submitted declarations and reparses them for job views. After it accepts
a file with the key, removing it from the project does not make a downgrade safe: restore
coordinator state from before the first such submission, or keep a version that reads the key.

Turn it off only where the log says `Optimizations: symmetry...` and a run with it off finds the
same number of distinct states. On membership `Log`, both found 13,544,139 distinct states;
median CPU time fell from 391 s to 259 s. On models where symmetry halves the states (such
as Keeper), leave it on.

The supervisor records a level series as sequenced facts in an append-only JSON-lines spool in
the attempt directory, which the runner reports to the coordinator. A progress line
that reaches a deeper level adds its depth range and the increase in distinct states since the
previous level; intervening levels share that range's time and size. The supervisor passes every
output line to the progress parser and runs tlx with `-progress`; a heartbeat every ten
seconds retains the latest counters and resources during long levels. Each sample carries wall
time, cumulative running milliseconds, and progress resolution: 10 seconds for tlx (`-progress`,
the heartbeat interval) and 60 seconds for TLC, which prints once a minute and has no flag for
more. A TLC record is also marked `coarse`, so a reader knows its level times are the coarser
ones. Depth is the deepest discovered state, as TLC's
`ConcurrentTLCTrace.getLevel` reports it; with several checking threads level boundaries are
not sharp, so level sizes are approximate. The coordinator's Store merges older adjacent samples
at 1,000 records, marking merged ranges and preserving a count of resumes.
Before the first progress line, a heartbeat marks its counters unknown with `counts_known: false`.

Memory samples include cgroup v2 `memory.current` and `memory.peak`, and the checker's RSS.
Unavailable measurements are null. New tlx attempts (TLA and Quint) no longer record
`engine_accounted` at search end: the value came from the `-stats` report, not `-progress`.
The supervisor still records the value if present in engine output. Cgroup memory and checker
RSS sampling are unchanged.
Disk samples count regular files in `state/scratch` (the metadir) and `state/recover` (the
checkpoint copy), excluding wrq's checkpoint metadata. The walk is capped at 10,000 entries and
marks an incomplete measurement; it runs no more than once per heartbeat. It does not measure
the container writable layer outside those directories or the retained host checkpoint itself.
The runner reports the spool's complete lines while the container runs and reads the final
spool after it stops. A resume copies no series: the coordinator hands the earlier attempts'
series to the new attempt as its baseline, and the supervisor records the resume and continues
cumulative running time without queued or paused time. The resumed attempt numbers its own facts
from 1 and the coordinator appends them after the earlier rows, so the run has one series with
no repeated row. The coordinator retains the latest observed series when queuing a further
resume, including after a failed recovery; if final facts are absent, its last committed sample
supplies the known running time.

The supervisor streams engine output and writes `state/facts.json` atomically:
engine exit status and signal, elapsed milliseconds, cap exhaustion and a TLA
payload (counters, errors, memory exhaustion and a retained checkpoint path).
The runner copies `state/` out before cleanup and persists the facts in the
attempt. Settlement is pure and repeatable: an expected result passes, a
different completed result is `Unexpected` (client exit 1), and engine faults
are errors. Runtime or kernel memory-kill evidence is `Oom` even without facts.
Protocol 5 carries a paused outcome as its kind (`requested`, `cap`, `interrupted`, `resume_failed`) and text;
protocols 4 and 3, which carry the text alone, are refused with an update message, so update clients,
runners and the coordinator together. Protocol 2 requires an update.
At the cap the supervisor waits for a completed checkpoint before stopping the engine.
`wrq wait` exits 75 with the cap, queue probe and a resume command on stderr.
At big the command uses a placeholder for the higher limit the agent must choose.
`wrq tla resume ID [--size S] [--timeout T] [--memory G]` requeues it first on this host,
using a fresh attempt and a copy of the checkpoint. A failed recovery leaves it paused
with the reason and keeps the original snapshot. Runtime OOM remains exit 137; a kept
checkpoint permits resume, otherwise the report advises a new submission at the next size.
At big, a cap pause advises a longer `--timeout` and OOM a higher `--memory`, since no larger
size exists. An ordinary engine fault remains error even when a checkpoint was kept; host
restart and failed resume retain their checkpoint and pause with the reason in words.
The cap counts known running time across attempts, excluding queued and paused time;
an explicit resume timeout must exceed that elapsed time. No resizing is automatic.

Forwarding uses a separate thread with one 16 KiB buffer and a final drain of at
most 100 ms. A blocked sink cannot delay cap enforcement or final facts. Facts
mark `output_truncated` when streaming cannot finish; `state/engine.log` retains
the full engine output. Named failures compare the diagnostic's property field.

Explicit resubmission of a noncacheable result commits a new attempt number
before admission. Content ids and public job URLs remain stable; recovery and
log readers follow the current attempt even when an older one was evicted.

After building the image, `just ci test 'test(docker_tla_)'` exercises tiny
must-pass, named must-fail and unexpected configurations on both engines,
supervisor fact failures and the client/cache/restart path. These tests are
also included in `just ci gate`.
The pause fixture uses tlx's testing-only `TLX_CHECKPOINT_SECS=1` in its Compose
environment; production keeps the interval above. It also checks refused recovery,
checkpoint retention after log eviction, and repeated settlement after a simulated reboot.
