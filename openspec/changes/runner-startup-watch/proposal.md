## Why

Operators need to distinguish a slow runner start from one that is stuck. This change adds service-side startup reporting (#1232, part of #1231).

## What changes

- Publish startup steps and show the current step in `wrq version --runner`.
- Require successful readiness publication before resuming admission.

## Impact

The existing launcher and switch deadlines are unchanged. The launcher watchdog and legacy compatibility are separate work tracked in #1240.
