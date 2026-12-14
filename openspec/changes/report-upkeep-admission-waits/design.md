## Decisions

- The combined service tracks the current blocker and its monotonic age. An explicit queue hold takes precedence. Job list and detail responses omit the separate build label using the current fence, not the job cache.
- The runner reports whether it has launched and not yet reaped a build client. An older runner's reply without that observation, and a persisted build label at coordinator startup, do not establish that a build is running.
- Journal pass and step intervals with wall-clock endpoints and monotonic durations. Measure the write lock from acquisition to release; waits to acquire it are not hold time. Measure the synchronous retention tail and its local-attempt lock separately. A bounded journal channel drops records rather than holding up admission.
