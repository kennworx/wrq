## Why

Waiting on a finished job can spend minutes replaying retained output before reporting the known verdict (#1549).

## What changes

- Return the outcome and exit code of an already ended job without reading its log.
- Offer `wrq wait ID --replay` for retained output. Live waits and foreground `wrq run` still stream as before.

## Capabilities

### Modified Capabilities

- `client`: standalone wait on an already ended job.

## Impact

The first wait request carries an optional wire opt-in; existing clients and coordinators still interoperate. `just ci` continues capturing the full output of `wrq run` and reporting its step results.
