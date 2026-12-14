## Decisions

- Resolve the name in the job file, and validate the recipe and literal inputs in the uploaded tree before enqueueing. Hash the same inputs on the selected runner, independent of the Compose project name.
- Key the existing build operation by name and version. Keep failed generations available to their waiters while a new submission can retry the same key. Leave the shared Compose-build cache's retention policy unchanged.
- Use the versioned local reference for the main service in the existing Compose override. Build sidecars as before; do not require a tools installer or move an alias.
