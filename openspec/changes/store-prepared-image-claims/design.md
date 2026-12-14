## Decision

Store active claims, at most the latest release without its image map, and a monotonic token counter in an atomically replaced, synced snapshot. Compacting releases never resets the counter or removes an active claim. A separate, stable file lock orders both write handles and removal callbacks: inspect and persist under the lock, then keep the durable Starting claim until the caller can prove settlement. The lock is not held across container creation.

On reopening, the store preserves all phases. Slice 2b will reconcile stale Ready replies and retain uncertain Starting claims; this slice does not infer settlement. The removal callback cannot run through the production gate in this slice. Slice 3 must provide ownership, container-use and crash safeguards before enabling it.
