## Decisions

- The coordinator records the next desired state before the runner call. A failed or unacknowledged call is retried; pool admission stays blocked until the runner confirms unfreeze or the job settles.
- Reuse the ledger's frozen admissions to keep memory and release counted CPU. Keep the last frozen job at the top of the stack until it can return.
- Save runner pause/unpause intent before Docker changes and clear it only when the new freeze clock is durable. Recovery applies the saved direction to every surviving container before charging time. Use the saved timestamp if Docker already moved the main container; otherwise use the completion time. Manual model-check freezes do not change that clock.
- Do not freeze a job that cannot fit the unfreeze threshold even alone. If a reload or new history makes a frozen job too large, let it thaw once the pool is otherwise empty. Report settled frozen duration without samples separately from CPU and memory figures.
