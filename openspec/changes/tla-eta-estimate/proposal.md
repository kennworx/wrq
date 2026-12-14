## Why

#58 step 1 of 2: the TLA kind has a level series (#86) but nothing turns it into the time a check
has left. The CLI step (#58 step 2) needs that as a pure function with numbers it can print.

## What Changes

- A pure `estimate_levels` over a run's samples (depth, distinct states, queue, running time,
  resolution) gives the remaining running time with a confidence flag: `firm`, or `coarse` when
  the window it rests on holds once-a-minute (TLC) progress.
- It rates the queue over a recent window wide enough for the engine's resolution, and withholds
  the estimate, with a message, when the series has fewer than six levels, when the queue is not
  shrinking, or when no time passed between the samples.
- The TLA kind's `estimate` entry, `estimate_tla`, reads level records, skipping markers and
  repeated depths, and calls it.

## Impact

`wrq-runner` only: a new module and its tests, no wire or storage change. The `tla-execution`
spec and the glossary gain the estimate. Nothing shows it yet (#58 step 2); #88 later refines it
with earlier runs of the same configuration.
