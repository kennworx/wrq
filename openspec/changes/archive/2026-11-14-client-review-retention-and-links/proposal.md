## Why
Review of #32 found chained symlinks escaping the job tree, wait losing durable outcomes after
normal attempt eviction, and reconnect cursors suppressing warnings about newly omitted output.

## What changes
Validate the complete archive link graph before extraction/publishing, persist deliberate log
expiration before deletion, and return cursor-aware omission notices without replaying warnings.

## Non-goals
Changing outcome policy, retention limits, transport versions or adding a new command.
