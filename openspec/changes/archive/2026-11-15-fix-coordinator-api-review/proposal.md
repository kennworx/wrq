# Keep coordinator HTTP available and step timelines accurate

## Why

Review of #65 found an overload response that can block the coordinator behind a pipelined SSE
writer, ambiguous step jump targets, and timeline pairing that follows collection order across
streams instead of event time. These violate the existing API contract.

## What Changes

Run overload replies in one bounded responder outside the coordinator loop, pausing intake while
both normal handlers and that responder are occupied. Reuse the runner's step parser for exact
start-marker links. Sort step events by timestamp before pairing and normalize unmatched outcomes.
Add HTTP fixture regressions for all three findings on !70.
