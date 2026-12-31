# Summary

[Introduction](introduction.md)

# Using wrq

- [Quick start](using/quick-start.md)
- [CLI, MCP & Web UI](using/client-and-ui.md)
  - [CLI commands and ownership](using/cli-commands.md)
  - [MCP server](using/mcp.md)
  - [Embedded Web UI](using/web-ui.md)
  - [Who can control jobs](using/job-control-ownership.md)
- [Jobs, Models & Checkpoints](using/jobs.md)
  - [Container jobs](using/container-jobs.md)
  - [TLA+ and Quint model checking](using/model-checking.md)
  - [Attempt identities and ledger ownership](using/attempts.md)
  - [Job base images](using/job-base-images.md)
  - [Privileged containers](using/privileged-jobs.md)
  - [Compose job with a database](using/compose-db.md)

# Operating wrq

- [Bring up a job host](operating/job-host-operator.md)
- [Operating a pool](operating/pool-operator.md)
- [Runner maintenance](operating/runner-maintenance.md)
- [Diagnose container delays](operating/lifecycle-timing.md)
- [Scheduling & Pools](operating/scheduling.md)
- [Manager ↔ Runner & Iroh](operating/mgr-and-runners.md)
- [State & Restarts](operating/state-and-restarts.md)
- [Tools volume isolation](operating/tools-volume-isolation.md)
- [Manager ↔ Manager (Peer Sites)](operating/peer-sites.md)
- [Forges & CI](operating/forges-and-ci.md)
  - [Supported forges](operating/supported-forges.md)
  - [Polling and idempotent claiming](operating/ci-claim.md)
  - [Pool-wide CI placement](operating/ci-placement.md)
  - [Sizing and priority labels](operating/ci-labels.md)
  - [Filtering container API proxy](operating/ci-proxy.md)
  - [GitHub CI launch and claim](operating/github-ci-launch-and-claim.md)

# Reference

- [Architecture](reference/architecture.md)
- [API Contracts](reference/api.md)
  - [Manager HTTP API](reference/job-list-api.md)
  - [Draft peer contract](reference/peer-contract.md)
  - [Peer job sandbox](reference/guest-job-sandbox.md)
  - [Shared capacity accounting](reference/shared-capacity-accounting.md)
- [Glossary](reference/glossary.md)

# Development

- [Job image probes](development/generic-image.md)
- [Acceptance checks](development/acceptance.md)
- [Web UI](development/ui-requirements.md)
