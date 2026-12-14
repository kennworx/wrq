## Implementation

- [x] Mount only generated client status through bounded off-executor read dispatch.
- [x] Verify legacy parity for successful reads, stalled-tick fallback, delayed replies without fallback, and request validation; verify other reads progress during status saturation.
