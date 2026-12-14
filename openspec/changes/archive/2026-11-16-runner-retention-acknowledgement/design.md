# Design
Publish current references and explicit retired identities. Derive retirement only
from finalized attempts and prior attempts without a kept checkpoint. Old snapshots
cannot retire a start they predate, including after coordinator restart. An archive mutex excludes pruning
through start publication; maintenance read guards allow other attempts to progress.
Periodic maintenance uses a nonblocking write attempt so it never queues a writer
behind a build and prevents new observation readers.
