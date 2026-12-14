## Why

A ResumeFailed check cannot recover from its checkpoint. The owner needs the exact smaller fresh-run command without guessing a file or choosing an alias. See #1672.

## What Changes

- Accept `wrq submit --from ID --size SIZE` for an ended check or a paused check whose resume failed.
- Show that command in the shared pause guidance whenever saved inputs and a smaller size exist.

## Capabilities

### Modified Capabilities

- `client`: report and submit a smaller fresh run without selecting a local declaration.
- `coordinator-api`: replace a paused check using its retained inputs.
