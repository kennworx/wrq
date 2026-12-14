## Decisions

- Sample Linux `/proc/stat` on the independent host sampler every second. Derive interval busy percentages from checked counter deltas and keep timestamped intervals on the runner. Compute trailing averages there so gaps between coordinator requests do not remove otherwise valid intervals.
- The coordinator selects the current tests or lent CPU ids from each host's ledger and aggregates the runner's per-CPU averages. A separate one-second poll for remote hosts with a tests pool does not wait for Docker inventory. Failed polls leave existing readings until their five-second expiry. Lending changes the ids selected, not the counters read.
- Keep both readings on each existing host allocation row in a nullable column. Old rows keep their allocation figures and have no load reading.
