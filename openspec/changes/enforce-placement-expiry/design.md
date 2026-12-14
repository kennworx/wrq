## Decisions

- Run against the same local engine as the pool runner, but under a separate service lifetime and without the runner's state-directory lock. Restarting the runner must not stop this process.
- Serialize on the attempt's own stable lock file. Reread the durable deadline under that lock before sealing it; a restart retries a sealed attempt and cannot make it live again.
- Force-remove the containers with matching inspected owner, host and attempt labels, then verify their absence in a new successful engine listing. A stop command's return status alone is not proof. Retain the actual verification time, including if it is late. The five-second bound assumes the enforcer is scheduled and the local filesystem and engine can complete work in that interval; a fault is retried, not counted as a stop.
- Keep each in-flight stop and Docker process reap out of the scan path, with one check per attempt. Budget the first engine check against the original deadline plus five seconds, accounting for the time already spent detecting and sealing. Continue trying after a miss, preserving the actual verification time.
- The next change must supply the grants and fence launches against the sealed lease (no new containers after expiry). This step creates no leases in production and does not authorize take-back.

## Local record boundary for #1565

Under the private `placement-expiry` directory, `<attempt>.json` is keyed by the exact `wrq.job` attempt label and carries `host`, `instance` (the `wrq.runner` label), and `deadline_ms` (Unix milliseconds on the runner's clock). It starts without `sealed` and `verified_ms`. Writers use `<attempt>.lock` for the same advisory lock and publish JSON by fsync and atomic rename plus directory fsync. The lock file itself is never replaced. A renewal has to beat the still-held deadline under this lock; it cannot clear `sealed` or change the identity. Do not hold this lock across runner engine calls. The next change must arrange that a start racing expiry cannot create or recreate runnable containers after verification, and must check that the enforcer and runner reach the same engine before advertising support.
