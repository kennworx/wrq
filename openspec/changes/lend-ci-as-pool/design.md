## Design

Keep the queued CI marker under the saved name `no_lend` for compatibility. Decide lent eligibility from that marker and the current host config on each admission pass. This also governs which blocked jobs count against skip-ahead in the lent pool. Restart restores missing markers from queued CI job records; reload needs no queue rewrite.

Once admitted, the lent share is the source of truth for reclaim and growth. Reloading with CI lending off does not change that share. The existing synchronized CI move path updates the runner and its task containers, and later task creates use the published cpuset. The model job waits for the move to succeed.

The operator leaves the key out of the job host's `host.toml` until the fallback build understands it.
