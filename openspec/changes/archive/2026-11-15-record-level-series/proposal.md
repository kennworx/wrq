## Why
#86 requires level and resource history during a model check for later comparisons.

## What changes
Record live progress and periodic resource samples in a durable bounded database, expose them
with attempt observations, and continue them across checkpoint recovery. tlx prints every ten
seconds; TLC retains its coarser interval.

## Impact
TLA supervision, runner settlement, checkpoint snapshots, coordinator observations and checker image.
