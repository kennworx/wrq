# Forges & CI

The manager polls Git forges for waiting jobs. A CI runner starts for one job rather than waiting on a host for work.

1. Choose a [supported forge](supported-forges.md) and configure its credentials on the manager.
2. Follow [polling and claiming](ci-claim.md) to see how a waiting job enters the queue and when it can be withdrawn.
3. Check [pool-wide CI placement](ci-placement.md) to see what the selected host needs for a launch.
4. Use [sizing and priority labels](ci-labels.md) to request CPUs, memory and priority in the workflow.
5. Review the [filtering container API proxy](ci-proxy.md) to understand which limits apply to containers the workflow starts.

For GitHub Actions, see [GitHub CI launch and claim](github-ci-launch-and-claim.md) for the checks between observing a waiting job and confirming the claim.

#### `ci.shared-ledger`

The manager queues eligible workflow jobs as container jobs in the same ledger as submitted work. A runner starts only after admission to a host CPU pool.
