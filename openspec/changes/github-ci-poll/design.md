## Design

Poll queued runs then each run's jobs. Reuse the run's repository and metadata after checking its identity against the job. Use GitHub's reported head branch as the display ref; the run list does not establish a fully qualified ref. A listing is not withdrawal evidence.

Keep ETags, response pages and the rate-limit deadline in memory, scoped to one poller and its current credential. Follow only pagination links inside the configured API and make no requests during back-off.

Run `wrq github check --config host.toml` explicitly (add `--forge NAME` to pick a named table). It does not contact wrq services or mutate the forge.
