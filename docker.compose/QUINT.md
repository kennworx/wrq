# Quint checking (unified model-check image)

Quint and TLA+ share the single unified image `ghcr.io/martynovs/wrq-model-check:<model-check-image-tag>`,
published multi-arch to GHCR (or built locally with `just model-check-image`). It contains Node, upstream `informalsystems/quint` at the commit in `just/deps/quint.rev` with `docker.compose/quint-emit-dir.patch` applied at build time, the checksum-verified
Apalache distribution and the TLA+ checker tools (`tlx`, TLC, CommunityModules). The image
contains the compiler's distribution, so checking needs no network. Existing
tags are refused; change `model-check-image-tag` when its sources or pins change.
The host's `[tla]` identities must match the model-checking image, as described in
`TLA.md`.

A model-checking job can be declared as:

```toml
[jobs.holder]
kind = "quint"
model = "models/holder.qnt"
module = "holder"
init = "init"
step = "step"
invariants = ["ReleasedNeverActs"]
constraint = "now <= 6" # optional TLA+ expression
# temporal = "Eventually" # optional Quint temporal property
# must_fail = "ReleasedNeverActs" # optional expected violated property
engine = "tlx" # default; "tlc" is also supported
size = "small" # optional
# tlc_opts = ["-deadlock"] # optional; a state with no step is not an error
```

`must_fail` defaults to absent, meaning every check must pass. It must name a
declared invariant or temporal property. The supervisor runs `quint verify --emit-dir`
against upstream `informalsystems/quint` (commit
`8f5ca049111972f3cb64e7b4e5c18e71275b4dd3`, `v0.35.0`) patched with
`docker.compose/quint-emit-dir.patch`. Quint only exports the
checker directory; wrq runs the selected `tlx` or `tlc` engine. The patch lists one
checker invariant `q_inv_<Name>` per declared invariant rather than listing the
combined `q_inv`. The supervisor still drops a combined `INVARIANT q_inv` line
if present alongside named lines, since the checker reports only the first
violation. The `.cfg` stays in the kept emit directory for a resume. An invariant `must_fail` settles against the checker's `q_inv_<Name>`.
A different violated name, or a violation when `must_fail` is absent, is
unexpected. Quint commands other than model
checking remain container jobs.

`tlc_opts` is the TLA kind's field, and `-deadlock` is its only allowed option.
Without it a model that ends in a state with no step fails with `Error: Deadlock
reached.`, the checker's own default. With it, TLC and tlx do not check for
deadlock; an invariant violation still fails and is still named.
Each option is part of the cache id, and an absent field and `[]` are one job.

The pinned Quint commit, but not the patch content, is part of a Quint job's cache id:
any edit to `quint-emit-dir.patch` must come with a new `model-check-image-tag` and a `quint.rev` move
(or a documented reason that verdicts are unaffected). The models are typechecked and run by the
tooling Quint in `mise.toml` (`0.33.1`), while the checker image carries `0.35.0`.
The pinned Quint commit is part of a Quint job's cache id. This pin move changes the
cache id of every cached Quint verdict, as the earlier move from `c447806f` did.
No Quint verdict is reused across the move.

For the audit of the previous pin and proposed follow-ups, see
[docs/quint-npm-audit.md](../docs/quint-npm-audit.md).

A Quint job is a TLA job: it records the level series, facts, estimate inputs, pause probe
and checkpoint through the same code, and a resubmitted one is pinned to the host that holds its
checkpoint. While Quint compiles the model the supervisor records a heartbeat row every ten
seconds, so the job shows rows and running time before its first level.

The client includes the declared model and tracked or non-ignored `.qnt` files
in the source worktree, retaining relative paths for imports. The supervisor
emits a checker directory inside the container; checkpoint snapshots retain it
for resume. `wrq submit holder`, `wrq wait ID` and `wrq tla resume ID` use the
TLA lifecycle.
`just ci test 'test(docker_quint_)'` covers named-witness settlement and checkpoint
recovery with Fake Docker. With the matching image on a disposable Docker context,
`just e2e -E 'test(docker_quint_)'` checks the real holder and named witness.
