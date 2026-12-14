## Why

The third #1677 capture showed healthy sampler passes while published CPU readings froze for over a minute. A fresh cgroup reading still waited for the coordinator's observation and publication loop.

## What changes

Expose fresh local CPU measurements to HTTP job views without writing queue state. Bound HTTP status's wait for the coordinator and log the original observation and publication stages.
