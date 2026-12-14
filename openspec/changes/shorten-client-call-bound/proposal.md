## Why

A lost coordinator reply ties up an ordinary call for 30 seconds before the client can react. The owner set the new default to 10 seconds in #1742.

## What changes

Shorten ordinary HTTP and Docker exec calls without shortening requests that transfer large inputs or do heavier work. Leave the reconnect window and foreground lease grace alone.

## Capabilities

- Modified: `client`.
