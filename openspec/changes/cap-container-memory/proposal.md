## Why

A container job declares its own memory, and the ledger reserves that declaration for the job's whole run. Over the last 1,000 finished jobs they declared far more than they used (`test` 8 GiB for a 1.3 GiB peak, `cover` 22 GiB for 5.6 GiB), so the host's 120 GiB usable memory sat idle while seven queued jobs waited for "memory". The owner decided on 2026-11-18 to cap every container job at a host-wide limit, 8 GiB on the job host (#304).

## What Changes

- A host config key `[container] memory_cap = "8GiB"`; without it nothing changes.
- A container job whose declared memory is above the cap is admitted with the cap as its demand, not refused; its services share the cap as the job's quota (#315).
- The job is shown in words everywhere: `wrq status` and the job and Running pages say "declared 22 GiB, capped to 8 GiB", and a job that ends out of memory names the cap in its reason.
- A job file cannot raise itself above the cap and there is no per-job override; the operator raises the host key.
- TLA and Quint jobs, sized by `[sizes]`, are not touched.

## Capabilities

### Modified Capabilities

- `host-config`: the `container.memory_cap` key.
- `ledger`: a capped demand.
- `client`: the cap in words, and in the out-of-memory reason.

## Impact

`wrq-core` (`HostConfig`, `Ledger`, `ContainerJob::capped_to`, `MemoryCap`), `wrq-coordinator` (`start_job`, `Progress`, the job views), `wrq-cli`, the web page, `examples/job-host/host.toml`, the operator guide. The job record gains the optional `memory_note` and `progress.memory_cap`; no protocol bump, an older client ignores them.
