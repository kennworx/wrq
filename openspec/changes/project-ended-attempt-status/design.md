Add nullable integer and text columns to the ended job row. The existing attempt start column still determines attempt presence. Preserve false flags, absent text and empty strings as distinct values. The candidate uses the same serializer as the legacy job: an absent runner instance is omitted and an absent OOM reason is null.

Reset the bounded scan while retaining older ready keys. Commit the four columns and their checksum in the same payload-guarded update. Base projection invalidation clears them together for reconstruction on the next backfill.
