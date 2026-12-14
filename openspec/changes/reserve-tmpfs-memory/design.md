## Context

Compose's service-level `tmpfs:` mounts work without privileges, and memory observations already include shared memory. Admission previously considered just the job-file declaration.

## Decisions

- Read the same uploaded Compose tree used for privilege checks. Sum explicit sizes across the main service and its started dependencies; resolve `extends` and use only the surviving long-form volume mounts. Sum bytes before rounding the tmpfs reservation up to MiB.
- Retain the tmpfs part in the queue and admission. The combined total must fit usable memory, but only declared memory counts against the cap for the CPU grant ([#1643](https://git.pve.local/sergey/wrq/issues/1643)). Keep the existing clamp for jobs without tmpfs. Use the combined admitted limit when starting the job.
- Keep the total fully counted under admission by history: the measurements already include shared memory, so they cannot reliably distinguish the memory used by these mounts from other use.
- Use the existing host caps for now. Container jobs do not have a `[sizes.*]` class and a new host-config key would not be readable by older fallback versions. Use a coordinator and execution hosts that support this change, and drain or withdraw tmpfs jobs before a planned downgrade to versions without it.
