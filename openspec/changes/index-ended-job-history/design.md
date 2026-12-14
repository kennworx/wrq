## Decisions

The projection lives beside the original payload, not in another serialized record. The project and outcome indexes include every projected field, so their queries need no table-row reads, even if the payload overflows the row's page. A pending row is not returned by the typed queries. Its columns are populated together, and only for the payload the backfill read. Legacy end times and memory byte counts above SQLite's signed integer maximum are capped at that maximum in the summary only.

Schema setup is atomic; it does not decode or fill the ended rows. Both coordinator modes backfill on a separate connection after opening the service ledger. Each transaction handles at most 64 rows. Ledger saves and explicit level merges take SQLite's writer lock before reading, so a backfill commit cannot leave them trying to upgrade a stale read snapshot. An interruption leaves earlier batches committed and pending rows discoverable at the next start. The existing legacy write SQL remains valid and an explicit payload edit marks its projection pending again.

A reader that accepts the ledger schema can still read the unchanged `id, json` columns. A binary restricted to schema 8 must use the usual pre-schema backup, not bypass the schema fence.
