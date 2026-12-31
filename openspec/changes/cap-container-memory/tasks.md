## 1. Container memory cap

- [x] `[container] memory_cap` in the host config: off by default, zero or malformed refused naming the key.
- [x] The ledger holds a container job above the cap at the cap; a TLA or Quint job is untouched.
- [x] `ContainerJob::capped_to` lowers the job's quota to the cap; the runner starts the job with it.
- [x] `wrq status`, the job page and the Running page say "declared X, capped to Y"; the out-of-memory reason names the cap.
- [x] `examples/job-host/host.toml` and the operator guide carry the key at 8 GiB with the reason.
