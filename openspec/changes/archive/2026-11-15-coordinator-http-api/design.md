# Design

Use a dedicated HTTP listener with bounded concurrent request threads. Only the coordinator loop
reads its state or executes mutations; requests exchange snapshots/operations with that loop.
File scans and slow downloads run outside it. Keep the prototype's string `lines` and add parallel
`streams` and `sequences` arrays so existing consumers work and the page can distinguish stderr.
Indexes address retained records, starting at zero; durable sequences detect head/tail retention
changes during a tail. Stream the runner's atomic JSON snapshot with serde visitors, retaining
one record plus the requested window. Search retains only its bounded match list, raw downloads
use a bounded channel, and tails read bounded batches. Expired logs are reported explicitly.

Keep up to 120 resource samples in durable attempt status. Existing stores deserialize with an
empty series. Priority changes preserve ledger FIFO sequence and commit through the same handler
as CLI verbs. Loaded config time is coordinator startup time (config reload is currently restart).
