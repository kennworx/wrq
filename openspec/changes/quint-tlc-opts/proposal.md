## Why

The acceptance run of #104 found that 8 of the external project's 22 Quint specs end `Error: Deadlock reached.`: the models end in a state with no step. The checker treats that as an error unless run with `-deadlock`, and a Quint job could not pass it.

## What Changes

- A Quint declaration takes the TLA kind's optional `tlc_opts`, validated to the one option `-deadlock`, sorted and deduplicated.
- `expand_quint` passes it to the checker, which treats a state with no step as no error. An invariant or temporal violation still fails and is still named.
- Each option is part of the content id; an absent or empty list is the id a job had before, so cached verdicts stay valid.

## Capabilities

### Modified Capabilities

- `job-file`: A Quint declaration may set `tlc_opts`.
- `quint-execution`: What the option does and its place in the content id.

## Impact

`wrq-core` (`QuintJob`), `wrq-runner` (`expand_quint`), the operator guides. No wire change.
