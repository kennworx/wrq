## 1. Pure host state machine (issue #140)

- [x] 1.1 Table tests for host states and events, job lost contact, pool placement and the config times.
- [x] 1.2 `host_contact`: `HostContact::step`, `job_contact`, `host_lost_message`.
- [x] 1.3 `Pool::contact`, `tick`, `host_state` and `outlook`; keep `available` in line.
- [x] 1.4 `[contact]` in the host config with defaults 30 s, 2 m, 10 m.
- [x] 1.5 Run clippy, the gate, formatting and strict OpenSpec validation; self-review.
