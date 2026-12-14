## Decisions

Append the tree and schema-11 checksum after the existing columns. Keep args as ordered child rows, including duplicates and empty strings. A path read from the legacy JSON is UTF-8; persist it as text without normalizing it.

Keep the schema-10 checksum and ready keys valid on upgrade so the existing HTTP reads need not go back to JSON. The nullable schema-11 checksum alone marks args and tree pending. Reset the existing scan to the indexed maximum id in the DDL transaction; no history is rewritten on open. The same dirty queue and scan feed both projections. Publish the checksum, tree and args together only if the payload still matches. Payload edits and legacy attempt changes already reset the schema-10 checksum and remove the ready key; additive triggers use both actions to clear the new fields.
