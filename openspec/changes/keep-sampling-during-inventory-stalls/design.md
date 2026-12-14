## Decisions

Keep one inventory refresh in flight per runner. Docker uses its existing bound; cgroup discovery and procfs reads share the inventory task, outside the sampler pass. After a short wait, the pass uses the last published inventory and reads current counters from its known cgroups. A cached listing is not evidence that a container exited. A new job may still wait for discovery. Record stage timing through a bounded, non-blocking log channel. These bounds isolate blocked I/O; they cannot guarantee progress when the host does not schedule the sampler at all.
