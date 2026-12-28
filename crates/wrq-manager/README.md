# One host's coordinator

Build `wrq` with `cargo build -p wrq-cli`. In the `wrq-runner` container, run:

```sh
WRQ_ROOT=/var/lib/wrq wrq serve --config /etc/wrq/host.toml --host pve
```

Keep `WRQ_ROOT` on durable storage. The process needs local Docker, Compose, GNU `timeout` and
`df`, and the runner dependencies described in `../wrq-runner/README.md`. It owns SQLite, a local
Unix socket, content-addressed gzip archives, unpacked job trees and attempt files. A process lock
excludes a second coordinator using that directory. Sibling job containers survive its restart.
On startup it recovers existing attempts; an admission with no attempt ends error, never retries.

Clients use the existing Docker context authentication:

```sh
wrq run gate
wrq submit gate -- extra-argument
wrq wait JOB_ID
wrq status --json
wrq ls --all
wrq cancel # latest job in this worktree
wrq cancel JOB_ID # explicit id can address any worktree
wrq priority JOB_ID 75 # queued jobs only; higher numbers go first
```

The Docker context and the container come from the client config (`wrq config show`: the `--context` flag, `WRQ_CONTEXT` and `WRQ_RUNNER_CONTAINER`, `~/.config/wrq/config.toml`, then `pve` and `wrq-runner`; `wrq config set context NAME` writes it). Each call executes
`docker --context HOST exec -i CONTAINER wrq vm VERB`, with a versioned JSON request and response; CLI calls need no network port. The job
file is `.wrq.toml` in the current directory or nearest parent up to the git root, or `-f FILE`.
Compose paths are relative to the git root. Git supplies the source inventory and repository name;
`.dockerignore` further filters it. `WRQ_AGENT` adds the optional source label.

`run` forwards stdout/stderr and owns a foreground lease; SIGINT/SIGTERM cancel it. `wait` starts
from the beginning of retained logs and never owns the job. Reconnects continue after the last
printed record. `WRQ_PROGRESS_SECS` defaults to 10 for queued status; `WRQ_CALL_SECS` defaults to
10 s for ordinary calls (see [client transport](../wrq-cli/README.md#client-transport) for exceptions).
The client reconnect window (`WRQ_RECONNECT_SECS`) defaults to 600 s and `WRQ_POLL_MS` to 500 ms. The service's
`WRQ_RECONNECT_SECS` sets the minimum foreground lease grace, default 660 s. New clients
request at least their reconnect window plus time for calls and polling. The coordinator
keeps the requested window across restarts; older clients use the service's configured grace.
`WRQ_ARCHIVE_CAP` is the client's compressed-byte cap (default 64 MiB); `serve --archive-cap` sets
the host cap, with an expanded tar cap eight times as large. Bad declarations and usage exit 64;
connection faults exit 69. Job outcomes retain their container code or use 137/124/130/70 for
oom/timeout/cancelled/error, with a reason on stderr.
Normal log expiration reports a notice and keeps the recorded outcome/exit code. Reconnects
report newly omitted output once per gap. Archive validation resolves complete symlink chains,
including forward references, before accepting a tree or reusing a stored archive.

One event loop commits admission before starting a compose project. Separate per-attempt calls
keep other jobs observable while builds run; no two calls mutate the same attempt at once.
Cancellation during that attempt's synchronous build is recorded immediately and sent to Docker
after the start call returns, within the runner's ten minute command bound. The timeout clock
includes build time for container jobs; the TLA supervisor owns its running time cap. Observation
faults retain CPU/memory reservations until settling succeeds.

<!-- src/service.rs: serve_inner_with_poll, poll_due; src/pool_service.rs: serve_inner, tick -->
The state is one document, so a save costs in proportion to every job the ledger holds.
In the combined `wrq serve` service, the loop polls the running jobs together in a poll round at
most once a second. The polls of a round share one listing and inspection of the runner's
containers, so a round starts two Docker processes plus two log connections for each
container, where each job's poll started a listing, inspections and a stats call of its own. The containers' usage is read apart,
from their cgroup files, and starts no process. A poll that moves no phase, fault
or level is saved with the next save, at most ten seconds later (a crash loses usage figures the
next poll reads again); an admission, an ending and a request that may change the queue are saved
at once. `ls` and `status` neither copy nor save the state, and the page's reads share one copy of
it for a second. The runner's cgroup observer sleeps while it watches
nothing, and searches the cgroup tree for a group it has not found at most every 250 ms.
An exit note can trigger an individual poll before the next round.

The pool coordinator does not use that one-second throttle: each pass can send a new
`runner-poll` for a pollable job once it has no in-flight call. The pool loop sleeps 100 ms
between passes, in addition to the time it spends doing work.

The storage trait atomically loads/saves the ledger, sources and results. SQLite is the default;
`store_tests.rs` contains the shared conformance suite for a future Postgres implementation.
TLA checking uses the [pinned checker image](../../docker.compose/TLA.md). For multi-host
placement and runner operation, see the [pool operator instructions](../../docs/pool-operator.md).
Quint checking, the web page and deployment remain later work.

The coordinator also serves the [HTTP API](API.md) on `WRQ_HTTP_ADDR` (default
`0.0.0.0:8080`), for the LAN reverse proxy. It exposes read-only jobs, host config and ledger,
windowed logs/search/downloads/SSE, cancellation and queued priority changes. CLI transport
continues to use Docker contexts and the local socket.

See [the pve operator notes](../../docs/pve-operator.md) for rootless Podman startup,
the example host config and reading status during the manual deployment on.

TLA inputs run in the pinned checker image and pause at a checkpoint when their cap is reached.
Declare a named job, with paths relative to the job file and EXTENDS paths relative to the model:

```toml
[jobs.safety]
kind = "tla"
model_dir = "tla/safety" # default: the job file's directory
spec = "Safety" # module name, without.tla
extends = ["../common"]
cfgs = ["Pass.cfg", { name = "Bug.cfg", size = "big", engine = "tlc", timeout = "2h" }]
size = "small" # optional; --size overrides it
engine = "tlx" # default
timeout = "30m" # optional running time cap
tlc_opts = ["-deadlock"] # optional; only this deterministic option is allowed
```

A `kind = "quint"` job takes the same `tlc_opts` (see `docker.compose/QUINT.md`): a model that
ends in a state with no step is `Error: Deadlock reached.` unless it is `["-deadlock"]`.

A configuration must pass unless its leading `\*` comments say `must fail PropertyName` or
`must fail deadlock`, as in tlcq. Every configuration produces one content id on stdout:
`wrq submit safety --size medium`. Use `wrq wait ID` to observe it. Names, size, timeout,
priority and source paths do not change the id; packaged file bytes, spec, options and engine
identity do. A passed or unexpected result is reused; other ended outcomes are requeued.
Paused content remains paused when submitted again; use `wrq tla resume ID --size big`
to recover its checkpoint, optionally overriding `--timeout 3h` and `--memory 90g`.
Wait exits 75 with a queue probe and resume instructions. Failed resumes keep the
checkpoint and return to paused with a reason. Resumes get fresh attempt identities;
the original checkpoint survives log retention and is never modified by recovery.
Configuration names must be unique within a job, even when their engines differ. Shared content
records each source's latest submission time, so scoped lists and `cancel` use that source's
submission order while the job keeps its original position in the ledger.
An undeclared size uses the running time of the last complete run in the run history for the same
project, job name and configuration (a resumed run counts all its running time), multiplied by
`history_factor`, choosing the smallest sufficient cap, or starts small with no history.

The host advertises its policy and engine identities through `capabilities`. Configure them in
the host file; an absent engine version refuses submission rather than reusing the wrong result:

```toml
[tla]
refuse_run = true # TLA and Quint use submit + wait by default
max_bytes = 16777216 # uncompressed input file bytes
max_entries = 2000 # files in one configuration's package
history_factor = 1 # multiplier on the last complete run's running time
# On pve `just runner-up` writes these two from the repo pins (`just/scripts/engine-identity.sh`).
# tlx_rev = "<immutable revision built into the host's image>"
# jar_version = "<SHA-256 of the TLC jars; jar_version computes it>"
```

The coordinator keeps the history of TLA and Quint runs per project, job and configuration, and
limits it in the host file. The values shown are the defaults:

```toml
[history]
keep_runs = 50 # newest runs kept per key
max_disk = "1GiB" # entries and level series together
```

A settled run drops the key's runs beyond the newest `keep_runs`, but never the latest complete
run nor the longest run. Above `max_disk` the series of the oldest runs go first, and entries go
last. Those two runs per key are never dropped, so the cap holds unless they alone exceed it.
`wrq status --json` shows the entries, series, bytes used and the cap in `progress.history` of
each TLA or Quint job, and `GET /api/v1/config` shows them as `history`. A changed limit applies
when the next run settles.

`GET /api/v1/history/runs` and `wrq tla runs --json` list a key's runs with filters (outcome,
complete, engine, comparability) and flag each run whose spec or configuration hash differs from
the reference as not comparable; `GET /api/v1/history/runs/:run/series` and `wrq tla series` fetch one
run's level series on demand. See [API.md](API.md).

Only `.tla` files from the model directory and listed EXTENDS directories travel, plus the
selected configuration as `model/job.cfg`. Hidden files and TLC trace modules are excluded;
module symlinks, unsafe names and packages above the host limits are refused. Tar metadata and
ordering are fixed. Container submissions keep git and Docker ignore filtering and unique ids.
