## Why

[#1671](https://git.pve.local/sergey/wrq/issues/1671) extends [#1660](https://git.pve.local/sergey/wrq/issues/1660) to the page. A failed resume offers another Resume on the page today, without explaining how the owner can recover.

## What changes

- Show the CLI's four next-action lines on the queue and detail pages for system pauses.
- Keep Cancel but hide the Resume form after a failed resume. Keep the form for cap stops and interruptions.

## Capabilities

- `web-queue`: recovery guidance on paused jobs.
