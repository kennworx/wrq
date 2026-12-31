## Why

After the first #1677 fix, several running jobs on the job host shared the same last reading for more than 90 seconds. A stalled listing or cgroup discovery still blocked the sampler before it could read any job.

## What changes

Refresh the inventory separately and keep sampling known containers while it is unavailable. Log sampler stages and their elapsed time without waiting for the log sink.
