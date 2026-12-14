## Why

Issue #82: a variable in a bind source currently prevents wrq's own CI Compose file from
running as a job, even when it resolves to a host socket outside the job tree.

## What Changes

Defer unresolved mount sources to the runner. Resolve the merged Compose config with the
attempt's saved environment and check every started service's bind sources before creating
volumes or containers. Keep rejecting paths in the job tree, naming the resolved path.

## Impact

Core override validation, runner preparation, Compose specifications and regression tests.
