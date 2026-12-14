## Decisions

Append nullable timestamp columns and a nullable schema-12 checksum. Use the existing exact unsigned integer encoding, including a real zero and values above SQLite's signed range. A reader requiring the timestamp pair treats a missing readiness checksum as pending.

Reset the scan to the indexed maximum ID without touching existing ready keys. The existing dirty queue and bounded scan feed the latest projection. If the older facts are already ready, write only the meter extension. Publish the timestamps and checksum together only when the retained payload still matches; payload and legacy attempt edits clear their readiness through the existing schema-10 invalidation.
