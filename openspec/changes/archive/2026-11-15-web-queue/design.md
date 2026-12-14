## Context

The React spike established fixed-height rows and 200-record windows. The coordinator API supplies records, search and live tail batches.

## Goals / Non-Goals

Show the queue and job details and navigate retained logs without holding the full log in the page. Hosts, history and TLA progress are separate work.

## Decisions

Build the page in a Node image stage and copy only its static assets into the runner image. Poll job data and use server-sent events for the tail. Keep a bounded cache of log windows.

## Risks / Trade-offs

The native scroll height reaches Chrome's limit at roughly 1.6 million 20-pixel rows; a scaled scrollbar is future work.
