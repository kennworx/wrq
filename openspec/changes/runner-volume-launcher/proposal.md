## Why

A runner container restart starts the image's binary even when a newer version was deployed into its state volume. The first step of #619 selects the volume version before the image reads config or state.

## What Changes

- The runner launcher selects the newest executable with a matching manifest and a protocol able to serve the image's clients, skipping versions a live switch has given up.
- It supervises the selected version, forwards signals and returns its status. Without a usable version it runs the image's service; an unreadable versions directory is reported as a state fault.
- An early child exit records a bounded stderr reason in `bad` and tries the next version; a newer candidate or removal of the marker permits retry. A stop signal is not a refusal.
- Before each start, the launcher reads the ledger schema without writing it and skips older versions without marking them bad.
- The version command lists the volume inventory through HTTP or the existing exec transport.
- Once reconciled and past the launcher interval, retain the newest three, the running version and the newest eligible launcher-compatible version; skip pruning when the launcher protocol is unknown.
- A live version switch keeps its existing process and socket handover, without invoking selection again.

Explicit retry, the page and remaining operator documentation are later steps of #619. Do not install this partial implementation on the production runner.

## Capabilities

### Modified Capabilities

- `runner-deployment`: volume selection and supervision at container startup.

## Impact

`wrq-cli`, the runner image's startup behavior, and `GLOSSARY.md`.
