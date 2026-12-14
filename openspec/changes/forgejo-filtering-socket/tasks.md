## 1. Filtering socket

- [x] Bind the job's filtering socket before starting one-job; close it when the job settles.
- [x] Read the published ledger cpuset at each create and reject incompatible options.
- [x] Forward other Docker requests and streams; wire the generated one-job config to the socket.
- [x] Cover placement, refusal, passthrough, and lifecycle using fake engine fixtures.

## 2. CPU moves (#1323)

- [x] Serialize create with cpuset publication and updates; fence moves on an unknown create outcome.
- [x] Track and move every task container; exercise lent CI only in fixtures.
