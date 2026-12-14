## Why

Implement #61 from the decisions in #17 and #22: a global queue places jobs across
configured hosts, each with a local runner. Keep existing single-host operation.

## What Changes

Add pure placement over host kind, platform and capacity, normalized load,
persistent-volume preference with a margin, and TLA host pinning. Use the existing
versioned JSON over Docker exec to send content-addressed archives at admission.
An explicit container `platforms` declaration is the compatibility contract;
Coordinator reply to Ask 59007 requires it only in a mixed-platform pool.

## Impact

Core placement, coordinator and runner services, CLI entry points, HTTP records,
platform declarations, tests and operator documentation. Host loss policy is
implemented by the following task #62. Checker execution is
owned by #55; this change preserves its admission boundary.
