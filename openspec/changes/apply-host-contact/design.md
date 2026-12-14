## Decisions

- **A miss is no event.** The state machine has `Answered` and `Tick` only, so a failed or
  timed-out call changes nothing by itself and the tick judges the silence against the last
  answer. A runner's own error reply still counts as an answer; a `@host` inventory reply from
  another host's runner does not.
- **The state machine owns `available`.** The inventory result no longer clears it on a single
  failed call; a host stops taking placements when it is marked silent, and takes them again at
  its next answer.
- **Restarts restart the clocks.** On start every host's clock is set to the start time and the
  host stays unavailable until its runner answers, so the coordinator's own downtime is never read
  as a host's silence and no job ends `host lost` because the coordinator was away.
- **Settling is the normal poll.** When a host returns, its jobs go back to `Running` and the
  usual `runner-poll` shows what their containers and files say; nothing is cancelled or started.
- **A job that ended `host lost` is final.** A late reply for it is ignored.
- **A runner interface.** The coordinator calls runners through the `RunnerClient` trait, so
  tests drive the loop with a fake runner and no Docker.
- **Only the host's own runner answers.** A reply, or a runner's error reply, counts as contact only
  when it names the host that was called; a context that reaches another host's runner is a miss.
  One compatibility exception: a log page from an older runner names no host, so it is accepted
  and counted unverified until runners are updated; a runner that names another host is refused.
- **Every runner call counts.** The calls a request makes itself (a log page, a checkpoint check)
  feed contact like the background ones, and a request that is refused and rolled back (a resume
  whose checkpoint check failed) still keeps the answers it met.
- **A returning host clears lost contact first.** The answer sets its lost-contact jobs back to
  running before the observation it carries is applied, so a job that ended or paused during the
  outage does not keep a stale lost-contact state.
