## Why

A startup that migrates the shared ledger and then misses readiness can leave its predecessor unable to start. A recovery snapshot alone still requires a stopped-runner restore.

## What Changes

- Prepare private SQLite copies and atomically publish cooperative schema raises at launcher startup (#1279, part of #1231).
- Enable isolation once the service can defer public requests through publication and reopen the final ledger (#1280).
- Retain the standalone pre-schema backup. Refuse insufficient space, uncooperative candidates, and changes to the original ledger instead of overwriting them.
- Keep production behavior unchanged until part 2c integrates the public-request boundary and reopening the published ledger.

## Impact

Runner launcher, startup watch, state-volume SQLite files, and operator guidance. No public command or configuration change.
