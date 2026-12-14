## 1. Topology description

- [x] Parse and validate topology facts and the host-config override.
- [x] Expose the override in the config contract and cover its round trip.
- [x] Document the override and its invariants.
- [x] Discover topology on runner startup and record it for the host.
- [x] Show topology in the hosts record and `wrq hosts` over HTTP.
- [ ] Add the Docker-exec hosts read and HTTP connection fallback.
- [x] Implement the pure topology-aware CPU choice.
- [x] Carry job-file names through the ledger and pool, including old-state recovery.
- [x] Apply the topology-aware choice to exclusive container home CPUs, with host and per-job policies.
- [x] Lend complete performance cores under the host CPU cap when topology is known.
- [x] Carry rounded CPU requests through admissions and show the server's clause in CLI and Jobs views.
- [x] Show the host-reported kind and siblings by CPU set on the Hosts page.
