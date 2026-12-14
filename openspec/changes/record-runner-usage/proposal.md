## Why

The existing thread CPU report is live only. Build switches and short-lived threads make its lifetime figures insufficient for comparing coordinator CPU before and after a deploy (#1738).

## What changes

Store minute figures for the process and its thread groups in the existing metric store. Every minute accounts for all process CPU, including the remainder that cannot be assigned to a measured thread. Retain hourly rollups when raw minutes expire. Store HTTP route cost deltas from the same minute and show the recorded
usage in Stats and `wrq status --runner`. Deploy verification is a separate step.

## Capabilities

### Modified Capabilities

- `container-samples`: retain typed coordinator process and thread-group figures.
