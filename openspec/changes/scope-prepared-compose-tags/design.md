## Decision

Use `localhost/wrq-build/<instance>:<key>` wherever the runner uses a prepared Compose build: build, readiness, Compose create, and age/disk eviction. Keep the build key and the declared base image tag unchanged. The persistent instance id keeps the tag stable across restarts without allowing another runner's readiness check to use it.

Legacy global tags are left in place. This slice adds no teardown path or claims; later slices of #1247 introduce claims and order removal against them.

## Pool upgrade and rollback

`PreparedImages` is unchanged on the wire; old runners cannot read a scoped tag from it. Switching either way across the tag change requires the [held pool cutover](../../../mdbook/operating/runner-maintenance.md#pool-cutover-for-prepared-compose-tags): drain admitted jobs, switch runners, then restart the coordinator before releasing the hold. The hold survives the restart, but prepared readiness and in-flight probes are in memory only. A queued job must obtain readiness again from the runner before it starts.