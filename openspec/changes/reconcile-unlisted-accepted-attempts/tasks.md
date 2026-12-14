## 1. Rule

- [x] Write the rule as a comment on #154 and this delta.

## 2. Implementation

- [x] Give accepted starts a sequence; report instance id and highest sequence in the `runner-retain` reply.
- [x] Send the last reply as the coverage of the next snapshot, per host; none after a restart.
- [x] Stop protecting an unlisted, covered, stateless accepted attempt in the sweep.
- [x] Test: an unlisted, covered accepted attempt that has local state keeps its protection.
- [ ] When `runner-orphan-sweep` archives, narrow its "Runner orphan reconciliation" protection sentence to match this change's exception.
- [x] Test: a start newer than the snapshot is kept; an unknown older one is swept after the grace; a known one is never swept; the owner's `wrq-runner` container (`wrq.acceptance=33`) is never touched.
