## Implementation

- [x] Retry daemon log HTTP errors once per stream and retain a diagnostic if they persist.
- [x] Preserve the container outcome, readable streams and replay positions.
- [x] Expose the diagnostic in the job note.
- [x] Cover persistent and transient HTTP failures and a missing container with fake Docker.
- [x] Specify the exception and validate the change.
