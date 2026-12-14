## Why

A short waiting sentence can hide the second pool's actual room. Operators need all CPU terms to distinguish a real load refusal from a readiness or hold issue (#1626).

## What changes

- Preserve the complete room explanation in the client API, `wrq ls`, and the Queue page.
- Add the queue head's explanation to `wrq queue status` with an optional response field. Do not change admission.
