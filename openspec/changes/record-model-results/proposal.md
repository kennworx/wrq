## Why

A model change should show which queue checks passed, how large the search was
and which jobs produced the evidence. See #1640.

## What Changes

- Generate and commit one results table per model directory, including TLA+ twins.
- Check the tables in the gate without submitting additional jobs.

## Capabilities and Impact

Extends `wrq-models` with a recipe and gate step. The runner and API are unchanged.
