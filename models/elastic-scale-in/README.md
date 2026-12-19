# Elastic scale-in and drain before removal

Bounded protocol model of the elastic host scale-in state machine
(`requested → booting → enrolled → serving → draining → removable → deleted`,
plus `lost → deleted` on boot timeout or spot preemption).

| Invariant | Checked contract |
| --- | --- |
| `inv_no_placement_while_draining` | New placements occur only while the host is `serving`, never while `draining`, `removable`, `lost`, or `deleted`. |
| `inv_removable_only_when_empty` | A host transitions to `removable` only with zero active attempts, zero unsettled placements, and zero pinned checkpoints. |
| `inv_delete_only_from_removable_or_lost` | Provider deletion is confirmed only from `removable` or `lost`. |
| `inv_deleted_is_empty` | A `deleted` host has zero active attempts, unsettled placements, and pinned checkpoints. |

`just models-check` runs typechecking, fixed-seed simulation, and six directed
traces (`quint test models/elastic-scale-in/elastic-scale-in.qnt --backend=typescript`);
`wrq submit model-elastic-scale-in` runs the exhaustive `tlx` check.
