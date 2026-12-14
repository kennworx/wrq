## Decisions

- Use the target container's local coordinator job list before publishing a version, so the guard works even when deploying from a predecessor that has no dedicated probe. This is a point-in-time check. Operators hold the queue to prevent admission between the probe and reload.
- Leave the filtering proxy in the runner for now. Handing over only its listener cannot preserve already accepted exec streams.
- Keep the existing placement layout. Ignore only the reserved placement name and its quarantine variants, not quarantined attempts. Check the socket registry, saved attempts and owned containers before deleting old placement data: a bind mount can survive a rename. Already-installed older binaries still have their original listing behavior.
