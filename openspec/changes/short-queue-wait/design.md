## Context

The Queue card receives the same host waiting records as the rest of the web page. Their full sentences can describe multiple pools or hosts and need more space than a table cell.

## Goals / Non-Goals

Keep the elapsed wait and its main cause readable at narrow and wide widths. Preserve the full sentences without changing the API, CLI, or other cards.

## Decisions

Derive the short form in the Queue UI, as pure functions of the waiting records, ignoring pool accounting when choosing the cause. The sentence prints CPU and memory figures whatever the job waits for, so `waiting_for` decides whether they are the cause. A memory-reservation hold takes precedence over resource figures. Keep the full reason, including secondary causes, in a native expandable detail with a hover tooltip. Give Job and Expected flexible shares of a fixed-layout, full-width table; put the model's expected length in Job, leaving two lines in Expected while the detail is collapsed. A job's hold reason has any length, so the text stays whole and CSS alone cuts it to one line.

## Risks / Trade-offs

Ledger wording may change; cover its current pool, brake, ramp, and hold forms in tests. Unrecognized detail stays available in the tooltip.
