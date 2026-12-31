# Design

Port the report parser, marker helper and recorded error cases from the external project's
origin/main `80a5fb01067fa1b81ab1413a34a21ccf1cfe3864`. The Mac starts one labelled
Compose project per invocation with uploaded source, resource limits, shared
registry/sccache and a target volume per checkout. A checkout lock serializes
access to target; atomic directories shared by worktrees implement the interim
CI slot limit. Signals reach the command group and cleanup precedes the report.
Every recipe starts an independent daemon-side cleanup owner before Compose can
create its resources. The clippy job remains socket-free; its owner receives the
socket. The owner waits for completion or a ten-minute launch deadline for a
missing/unstarted job. Client cleanup removes it last. A dead client's slot is
reclaimed only after its labelled containers and source images are gone. SIGKILL
regressions cover running jobs, partial launches and interrupted cleanup.

A CI-only Docker executable adds a run label to test-created resources. Compose
is inspected to generate a small YAML label override, preserving original build
paths and avoiding Compose 2.40's normalized-JSON volume-label merge error. The production
runner and local Docker calls remain independent of CI. Alpine comes from
mirror.gcr.io because Docker Hub requests from the job host may time out. Only socket-bearing
test/gate containers start siblings through the socket; clippy has no socket.

The report consumes depth-1 step markers. Combined nextest compilation/execution
is split at nextest's Starting line. The shared nextest parser rejects incomplete
runs even after an exit-zero process. The entry merges stdout and stderr before
executing a recipe: Docker transports the streams independently, so separate
streams could let a step's result marker overtake nextest's diagnostics and
Summary. A transport-order regression exercises the entry script and the report
together. No Node, bun, browser, model checker or database tools enter the final
CI image.

Failed test reports retain positive cgroup `oom_kill` evidence alongside killed
tests and their Summary; an ordinary SIGKILL without that evidence stays a signal.

Socket validation uses the runner's completed-Podman-state and Podman-log fixes
from #49 and #51. This change keeps production runner behavior independent of CI.
