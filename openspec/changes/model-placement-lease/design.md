## Decisions

- Journal each issued deadline before sending it. Reclaim against that deadline, not the last acknowledged grant. Match replies to the current attempt and use the deadline carried by the answer, with a clock-error margin.
- Assume durable storage and expiry enforcement independent of the runner service. Keep the Job's renewal horizon finite. On loss allow one fresh attempt when opted in; otherwise fail. After peer loss that retry is local only.
- Until acceptance is acknowledged, send the full offer with any refreshed deadline. A lease-only update is not authorization for a first start.
- Simulate using the proposed timings in Quint and enumerate a smaller timing instance in TLC to check fairness and eventual settlement. This is not a Rust replay or a proof that the implementation meets the assumed clock or stop bounds.
