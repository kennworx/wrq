## Decisions

- Preflight the exact image on the admitted cpuset under the existing launch fence. Pass that ID to Compose rather than resolving the tag again. A boot change and cleanup can settle an unanswered removal.
- Materialize the executable's bundled script bytes in attempt storage. Resolve that directory through the runner's mounts when containerized; do not ask Compose to create a missing source directory.
- Keep namespace selection in the wrapper. An explicit Compose entrypoint and command avoid guessing how to combine a foreign image's ENTRYPOINT and CMD. An image with bundled scripts retains its own entry.
