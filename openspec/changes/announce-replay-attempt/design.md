## Design

The HTTP replay client retains the response attempt and sends it with the next cursor. The coordinator resets a cursor belonging to another attempt and identifies that transition. The follower resets its local cursor before consuming the returned chunk and reports the transition on stderr, separate from job output. When the response has no attempt, the follower preserves the previous behaviour.
