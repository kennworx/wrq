## Decisions

CPU and memory labels select independently; an omitted dimension uses its configured default. Malformed, duplicate, and unsupported sizing labels refuse placement with a reason, leaving the handle unrecorded. Other labels do not affect sizing. Values are positive; defaults need not appear in the offered sets. Existing snapshots acquire the defaults through serde.
