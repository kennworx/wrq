## Design

The coordinator refreshes transient key profiles for waiting and running pool jobs before admission. Each host uses its own history settings; a running job's observed attempt start gives its elapsed time. The ledger checks ten-second steps through the configured horizon, retaining the previous single-figure rule when the switch is off. Unknown profiles and missing buckets count at the declaration; at step zero a running job's live peak can raise its count. The last bucket continues past the end.
