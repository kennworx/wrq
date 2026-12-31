# Filtering container API proxy

Ephemeral CI runners create workflow, service and `docker://` action containers. `wrq-runner` gives each attempt a filtering proxy instead of the raw host Podman or Docker socket.

#### `ci.container-proxy`

The proxy applies the attempt's current cpuset to each container creation and rejects a conflicting cpuset. Stopping one attempt's socket must not interrupt another attempt.

#### `ci.runner-limits`

The ephemeral runner runs within its admitted cpuset and memory cap. When jobs share a pool cpuset, each keeps its own CPU quota.

#### `ci.task-limits`

The proxy enforces the current CPU and memory limits on new workflow and service containers, even when a Gitea daemon still requests its larger pre-claim grant.

#### `ci.live-placement`

A pool growth or reclaim moves existing task containers to the new cpuset and applies it to later creations without increasing the job's CPU quota.

#### `ci.create-fence`

A placement move waits for an in-flight create even if its client disconnects. If the engine reply is lost, the move stays blocked because a container may have started.

#### `ci.cpu-readback`

After a Gitea grant shrinks, the runner accepts only a bounded CPU limit reported by the engine. Missing, unlimited or contradictory quota readings do not confirm the change.

## Container isolation

#### `ci.container-isolation`

The proxy rejects privileged containers and requests to share the host's network, PID or IPC namespace. A workflow cannot override the assigned cgroup parent.

#### `ci.mount-policy`

For GitHub and GitLab, the proxy blocks host binds and unapproved named volumes in either mount syntax. Changing the case of a field or supplying conflicting fields cannot bypass the policy.

#### `ci.gitlab-volumes`

The GitLab runner may use its own build and cache volumes only for the admitted project ID.

#### `ci.workflow-tools`

When a workflow mounts the tools volume, the proxy mounts runner scripts read-only. If it cannot supply those scripts, it refuses the create request.

#### `ci.workflow-ca`

When the one-job runner uses a [placement certificate](ci-placement.md), wrq supplies its read-only mount and trust settings to the runner and workflow containers.

## Ownership and usage

#### `ci.task-labels`

The one-job runner's task options include `wrq.managed=true`, `wrq.component=ci-task`, `wrq.job`, `wrq.host` and `wrq.runner`. The proxy stamps each create with the attempt owner.

#### `ci.task-control`

Freeze and thaw apply to every matching managed container, not to another job's containers.

#### `ci.task-sampling`

CI usage includes the runner and its workflow and service containers, excluding containers from other jobs, hosts or runners.

#### `ci.task-cleanup`

After a forced stop, the runner removes the attempt's leftover containers and network. It keeps resources whose ownership it cannot establish.

#### `ci.pool-lending`

CI jobs use the tests pool unless the host enables `lend_ci_as_pool`. The restriction on borrowing lent CPUs survives restart.

#### `ci.demand-key`

The manager groups measured CI demand by repository, workflow and job, not by branch.
