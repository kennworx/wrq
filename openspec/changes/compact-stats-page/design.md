## Decisions

Use `overview` for job groups and general job details. Reuse the full `names` table for model details, requesting the selected kind from the Stats API. Encode project and name separately. Prefix empty and dot segments with `~` before encoding, and double a literal leading `~`. Read filters and window from the URL, and keep the displayed answer's filter suffix with it so pending requests cannot retarget its links.
