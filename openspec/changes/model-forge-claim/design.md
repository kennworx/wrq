## Context

A local queue entry is not a forge claim. Forgejo chooses the winner of an exact-handle race, while label-based assignment may choose any currently matching task. The model addresses distributed coordination rules 5 and 6 from #1344, not the concrete adapters.

## Decisions

- Use a single bounded Quint model with exact-handle, conservative pre-check, unchecked, and forge-restricted modes. Track execution starts and reports at the forge independently from local runner/container lifetimes.
- Test stale and changed views explicitly rather than claiming that a pre-check authorizes later forge assignments. Treat restriction of the entire assignment scope as a separate stronger assumption.
- Use a single-handle TLC projection for temporal checks, with stale sightings and ephemeral withdrawal. A site must eventually stay eligible. Admission and claiming require strong fairness; fresh polling, exact-handle start, refusal and cleanup require weak fairness. The projection excludes false omissions that cancel and suppress a live handle, and competing tasks that block the pre-check.
