## Implementation

- [x] A `Sampler` interface and the cgroup reader behind it, with its tests (`stats.rs`).
- [x] The fake Docker feeds it through cgroup files; the runner tests read them.
- [x] The runner unit mounts the host's cgroup tree read-only; docs say so.
- [x] Validate the OpenSpec change and run project checks.
