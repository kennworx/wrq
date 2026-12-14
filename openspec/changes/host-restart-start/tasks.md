## 1. Host restart

- [x] `decide` ends a started attempt with no containers and no stop marker `interrupted by a host restart`; the changed boot id gives the same reason.
- [x] A model check with a complete checkpoint becomes paused for both (`with_checkpoint`).
- [x] Tests: the decisions, the pause mapping, the queue after a restart, and a Docker test of a killed service with its job containers removed.
- [x] The glossary and the operator guide use the new reason.
