## Why

#86 step 2b: after the runner's own series database is gone, an observation still
carries the whole report of a run. A long or often resumed run makes that report grow
without limit, and every observation replays every stored fact.

## What Changes

- Bound the per-run level report at the store's cap by merging adjacent rows, and
  report the latest stored sequence with it.
- The coordinator acknowledges the last sequence it stored in each runner request;
  the runner sends only newer facts.
- Protocol 4 stays and still accepts protocol 3, which ignores the acknowledgement.

## Impact

Coordinator observation, runner request and reply, TLA execution docs.
