## 1. State retention

- [x] Parse the optional retention block with defaults.
- [x] Gate local attempt pruning on exact coordinator confirmation and retain expiration markers.
- [x] Apply an archive age floor and report a sweep's removals.
- [x] Test fake-clock boundaries, live job protection, and expired output replay.
