## Design

The ledger remains the authority for assigned CPUs and memory. Expansion uses its admission and the host size time cap, replaced by an explicit timeout override as decided in #14. The generated compose service uses the checker image and receives its packaged inputs with Docker cp before start. No bind mount of the job tree or per-job image is needed.

The supervisor writes an atomic generic facts envelope with a TLA payload under `state/`. The runner copies that directory out before cleanup, saves those facts in the attempt and applies a pure, repeatable settle function. Container OOM and cancellation take precedence over engine facts. Missing facts after a normal supervisor exit are a wrq error. Engine flags and verdict parsing follow tlcq.

The time cap stops the child and records cap exhaustion. Checkpoint-based pause/resume and its public outcome belong to #56.

Protocol 2 introduces `Unexpected`. Responses to protocol-1 clients retain their version and map that outcome to the existing `Failed(1)` representation; durable state keeps `Unexpected`.
