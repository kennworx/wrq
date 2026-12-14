## Why

The coordinator's Linux task list shows dozens of threads with the binary's name, making the CPU usage reported in #1645 hard to attribute.

## What changes

Name the service threads and pools for Linux process tools. This step changes neither how they run nor what the client reports.

## Capabilities

### Modified Capabilities

- `runner-deployment`: service thread names in Linux process tools.
