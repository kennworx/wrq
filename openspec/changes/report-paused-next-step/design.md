## Context

The coordinator resumes an interrupted check with saved overrides. A failed resume calls for cancellation or, when a smaller size exists, a fresh run.

## Decisions

- Render once in Rust from the pause kind and recorded job; expose those lines as optional `next_steps` for the page. Do not change the page in this step. Use twice the recorded time cap (and more than the recorded runtime) for a time-cap stop; do not treat a disk cap as a timeout. Do not request a size for a TLC checkpoint that fixes the CPU count.
- Include cap stops in text `ls --paused` per #1660. Keep the earlier `pause-kinds` filter for `--json` and the page. Carry optional size and fixed CPU count in HTTP listings so text does not need separate lookups.
