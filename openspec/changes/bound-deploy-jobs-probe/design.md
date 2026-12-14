## Design

Add `vm ls-active` over the same local coordinator socket and published snapshot as `vm ls`. Filter by phase before building the response. A distinct verb ensures that an older runner rejects the request instead of ignoring a filter and returning the full ledger.

The deadline is a deploy option with an environment default, not a host config key that older binaries would have to parse. The existing `--force` override still applies.
