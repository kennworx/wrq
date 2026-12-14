## Why

Issue #761 requires wrq-built images to follow the running wrq version while retaining a rollback version. A pure planner makes the destructive decisions testable before the runner acts on them.

## What Changes

- Plan retention by inspected image id and reference, retained versions, use and explicitly protected names.
- Keep tenant images and job-built images outside this version scheme, and preserve images lacking version metadata.
- Identify stale version tags independently of old version records while retaining content tags and a needed image's last reference.

## Impact

B1 adds pure `wrq-core` policy and tests only. Subsequent steps implement inspection, retagging, execution, the CLI, startup integration and version-directory retention; this change performs no Docker operation.
