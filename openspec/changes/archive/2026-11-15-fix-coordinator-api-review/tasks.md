- [x] Reproduce saturated pipelining and keep overload replies off the coordinator loop.
- [x] Reproduce ambiguous jump targets and match parsed start markers exactly.
- [x] Reproduce reversed cross-stream events and build chronological normalized steps.
- [x] Self-review the complete fix and verify all three regressions.

The project push gate is run on the committed head before pushing and recorded in the Merge
Request, followed by final formatting and a check that the tree is unchanged.
