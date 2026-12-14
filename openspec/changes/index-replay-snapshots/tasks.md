## 1. Serve replay continuations from prepared data

- [x] Reuse the published job for ordinary current-attempt continuations.
- [x] Seek by cursor within a bounded index of validated attempt snapshots, and invalidate on file replacement or expiry.
- [x] Prove the replay path avoids repeated coordinator operations and retained-log scans; compare the same 30-second fake queue before and after.
