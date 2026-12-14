## Decisions

- Measure logical regular-file bytes using metadata, not content reads. The scan counts the ledger and sample SQLite sidecars with their databases; backup directories and legacy ledger copies count as backups. It does not follow symlinks or count files outside the listed kinds.
- Start at most one scan per runner per minute on a separate thread. Probe the SQLite paths before walking trees. Each kind has 10,000 directory entries and 50 ms within the overall 250 ms deadline, with a 64-directory depth limit. Time is checked before opening a directory, advancing its iterator, or reading metadata; a call already in flight may finish later.
- Report the combined state root on a combined host. On a split host report only its runner's volume, not the coordinator's separate volume. A completed empty kind is zero. The optional `incomplete` map marks each cut kind as partial if it has a subtotal, or unknown if its byte field is only a placeholder.
- Carry the last result in the optional runner-info field, with no protocol bump. The coordinator uses it for presentation only and does not persist it.
