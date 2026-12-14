## Why
A long-running job can keep the queue idle during a deploy (#1383).
## What Changes
Bound deploy holds without changing manual holds or stopping jobs. Configure the limit on the deploy, not in host config.
