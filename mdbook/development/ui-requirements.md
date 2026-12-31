# Web UI

The [Embedded Web UI](../using/web-ui.md) uses the same job labels across the queue, job details and history.

## Peer queues

#### `ui.peer-views`

The dashboard distinguishes fresh peer queues from stale ones and shows each job’s project, name and branch. It hides empty peer queues.

#### `ui.steal-progress`

An active steal shows the project, job, branch, capacity, host and stage. The list disappears when no steals are active.

## Job icons

#### `ui.job-cell`

The first line identifies the project, job and branch or worktree. The second line shows kind, source and status icons, with a visible number for non-default priority.

#### `ui.icon-labels`

Each job badge has an accessible name and displays its label on keyboard focus or pointer hover. The legend below matches the labels in the UI.

#### `ui.copy-job-id`

The copy button copies the full job ID without opening the job. The row shows a check mark only on success and reports a failed copy in place.

| Icon key | Meaning |
| --- | --- |
| `container` | Container job |
| `tla` | TLA job |
| `quint` | Quint job |
| `forge` | Forge CI job |
| `branch` | Git branch |
| `paused` | Paused job |
| `lent` | Lent CPUs |
| `size` | Job size |
| `unknownSize` | Unknown size |
| `priority` | Job priority |
| `split` | Split job |
| `copy` | Copy job id |

## Queue and job controls

#### `ui.queue-snapshot`

The queue follows continuation pages until it has all active jobs. Each waiting job shows its position and the reason it cannot start.

#### `ui.snapshot-age`

When a refresh fails, the dashboard keeps the last snapshot visible and shows its age.

#### `ui.job-controls`

Container jobs offer only cancellation and queued priority changes. TLA+ and Quint jobs expose the same model controls for equivalent states.

#### `ui.confirm-control`

Destructive controls require confirmation before the UI sends the request.

#### `ui.resume-form`

The resume form sends only the size, timeout and memory overrides the user supplies. Invalid numbers prevent submission.

#### `ui.control-errors`

A refused control displays the manager’s error.

## Logs and progress

#### `ui.attempt-viewer`

Opening an earlier attempt fetches bounded windows for that attempt. Only the current live log follows the tail.

#### `ui.log-services`

The viewer labels lines by service. Jobs with sidecars open on the main service and let the reader reveal the hidden lines.

#### `ui.log-severity`

The viewer does not mark a line as an error just because the job wrote it to stderr.

#### `ui.log-reset`

When the server replaces the log, the viewer discards the previous log’s cached lines.

#### `ui.log-retention`

If an earlier log has expired, the viewer reports the retention policy. A missing log displays the server’s reason instead.

#### `ui.model-progress`

Running model checks show the time cap, state count, rate, level and estimated completion. A resumed check keeps one chart with the resume points marked.

## Host capacity and history

#### `ui.host-allocation`

Hosts groups CPU IDs by job in ID order, reports the allocation for each range and shows the total for a split job.

#### `ui.host-disk`

Hosts shows free disk space and warns when the host falls below its configured floor.

#### `ui.sample-freshness`

The dashboard distinguishes missing and stale CPU readings from measured zero use.

#### `ui.ended-jobs`

Ended jobs show the outcome, exit code and explanation. When the result set shrinks, the viewer returns to the last available page.

#### `ui.stats-coverage`

Stats distinguishes sampled use from ledger reservations and identifies when coverage begins for each pool.
