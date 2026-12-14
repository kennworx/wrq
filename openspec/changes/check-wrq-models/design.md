## Decisions

- Run typechecking and a deterministically seeded, bounded Quint simulation through one shared script. The standalone entry queues a container job; the socket-free gate runs the same script inline. Reject a simulation that produces no initialized trace, even if Quint exits successfully. The native Quint kind always prepares and checks a model, so it is not suitable for the short recipe.
- Keep each deep check as an explicitly capped native job. The example uses the Quint kind's existing translation and runs tlx. Reserve hand-written TLA+ and TLC for properties the Quint path cannot check.

## Trade-offs

Simulation checks sampled traces only, not a proof. Full checking can be much slower, so it runs outside the gate.
