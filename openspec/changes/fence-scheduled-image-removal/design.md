## Decisions

- Register unresolved probes before launching them. The sweep reads live keys and keeps the registration guard through reservation, never through engine reads or deletion.
- Alias lookup and publication serialize against writing a removal reservation, then reject an image ID with a pending reservation. Recheck the candidate under its durable marker immediately before trying deletion.
- Exclude concurrent one-time apply without holding the alias lock across scheduled inventory or engine waits. The alias protocol covers wrq's participating writers, not direct engine writers.
