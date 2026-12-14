## Decisions

Reuse the runner's existing cgroup `io.stat` counters and one container listing. Keep high counters by container ID and device, then report the sum by runtime name. If a name is reused in the same attempt, add the distinct containers' observed values. Keep a readable zero, but omit containers without a reading. As with the job total, writes after the last readable sample may be missing.

Save the high counters by container ID and device with the attempt before retiring the sampler's counters. After recovery, merge each device by maximum before summing by runtime name. The job total still uses the current runner's counters. Sampling requires readable `memory.current`, not a complete memory split.

Keep writes separate from the memory series. Include the runtime name on memory splits when it differs from the map key. Attach older service-keyed samples to a runtime name only when the newer samples agree on that name.
