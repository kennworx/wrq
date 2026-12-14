## 1. Reclaim and growth at run time

- [x] Move a job's containers to a cpuset, treating an exited container as moved.
- [x] Reclaim before admitting a model job held back by lent ids; keep it waiting with the reason when a borrower cannot be moved.
- [x] Grow every lent borrower to the whole lent pool when a TLA or Quint job ends.
- [x] Never lend to a CI job; save growth before moving and retry it; choose the reclaim candidate by admission's order.
- [x] Count each applied reclaim in the allocation figures.
- [x] Initially refuse `lend_tla_as_pool` in pool mode; superseded by `pool-host-tla-lending`.
- [x] Exercise the scenarios, including switch-off with a borrower running.
