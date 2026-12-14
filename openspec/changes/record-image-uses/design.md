## Design

A runner-local SQLite table records image IDs, references, source project and originating job. A row identifies either the runner's attempt or the prepared build's key and generation; preparation does not invent an attempt. Upserts keep the first and last observation for the same identity and role. Older runners ignore the additive file; no attempt is rewritten or backfilled.

Resolve and inspect local base references in a bounded, best-effort preflight before launch, outside the combined admission guard. A row samples what the local engine resolved at inspect time. A concurrent retag or refresh pull can make a later build or create consume a different ID, and a cold reference can produce no row. These are advisory observations: a missing row is not evidence of no recent use.

Only a build-scoped output receipt records production. A created Compose container identifies its backing image, not who produced it, so direct Compose has no `built` row without a receipt. This does not change the legacy attempt projection used by cleanup. Intermediate and dangling IDs without receipts, and results lost before commit, remain unverified; neither tags, inherited labels nor inventory changes fill the gap.

Recording is independent of teardown and scheduled removal in this change. The next step of #1759 applies the retention rule and prunes stale rows.
