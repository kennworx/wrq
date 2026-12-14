Store each entry by job, detail sample position and exact container key. The runtime name is separate nullable text. Use the ledger's integer or big-endian blob encoding for all four unsigned memory counts. No child rows means an empty map: both an omitted map and an explicit empty map deserialize as empty and are omitted from the public job.

Schema 16 resets the bounded scan without clearing older ready keys. Guard writes by the unchanged legacy payload and commit the rows with their readiness checksum. Base projection invalidation clears the new checksum; ready-key removal deletes the child rows.

Read the typed rows by job, then match their position to the ordered detail samples, not to their timestamps. The whole-Job oracle compares against legacy jobs with payload reads denied on the candidate connection and keeps its allowlist empty.
