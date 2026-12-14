## Context

`DESIGN.md` section 8 and #19 decide the route. Admission assigns CPU ids after the request is built, so the request renders its runner config for a given cpuset instead of holding one.

## Decisions

The request names the registration by host path and never reads it; mode checks and file writing belong to the later writer. The generated config file is named by a digest of the handle, so an opaque handle never reaches a path. The handle is a single argument, refused when empty, leading with `-`, or holding whitespace or control characters. The default profile is 4 CPUs and 8 GiB until size labels (#64). The default CI priority is 200, above the container (100) and TLA (50) defaults.
