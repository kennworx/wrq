## Why

On 2026-11-17 the job host's Podman volume filled ([#254](https://github.com/martynovs/wrq/issues/254)). The
free-space floor stops *new* jobs, but a running medium or big check writes tens to hundreds of GB to
its scratch (`state/scratch`), its recovery copy (`state/recover`) and, for Quint, its emitted model
(`state/emit`), and nothing bounds it ([#278](https://github.com/martynovs/wrq/issues/278)).

## What Changes

- A size in the host config may set `disk_cap` (a size such as `60GiB`, above zero). A size without it
  has no cap. `examples/job-host/host.toml` sets 20 GiB for small, 60 GiB for medium, 150 GiB for big.
- The supervisor measures the three directories on its heartbeat, by the length of every file, within
  a time limit instead of the old count of 10,000 entries, and stops the engine at once when the sum
  reaches the cap of the job's size.
- The stop is a `cap` pause when a complete checkpoint exists (`at its disk cap of <cap> (<size>
  reached); checkpoint <name>`), and an error naming the cap and the size reached when none does. A
  resume with a bigger size has the bigger cap.
- `wrq status` shows the disk against the cap of a running check (`disk 12.3 of 60.0 GiB`); its JSON
  has `admitted.disk_cap_mib` and `progress.disk`; the job page shows it in the progress panel.
- The operator guide names the caps.

## Capabilities

### Modified Capabilities

- `host-config`: the `disk_cap` of a size.
- `tla-execution`: the stop at the disk cap.

## Impact

Host config (a new optional key per size), `ExecRequest` (a new optional field), the job record's
`admitted` (a new optional field) and `/api/jobs/:id` (`tla.disk_gib`, `tla.disk_cap_gib`).
