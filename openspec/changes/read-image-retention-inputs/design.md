## Design

The retention reader returns the latest base observation across projects for each ID and the receipt-backed IDs whose originating jobs the caller positively confirms are finally ended. It does not consult local attempt files for finality. An absent optional database is an empty input, not evidence that an image is unused.

At the end of a successful scheduled pass, the sweep thread examines at most 128 rows starting after a durable cursor. It removes rows at least one day old only when their immutable IDs were absent from that pass's inventory. The cursor advances even over kept rows and wraps at the end. Selection, deletion and cursor advance commit together without Docker calls or the admission lock. A failed sweep skips pruning; the transaction rechecks stop before committing and rolls back both changes if stop was requested. The one-day minimum here guards provenance maintenance; it is not the inactive base-image deletion rule.

No retention input changes deletion eligibility in C2a. Later activation needs the queue-use interlock and must not interpret missing sampled rows or missing local state as deletion authority.
