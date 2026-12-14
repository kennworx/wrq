## Why

Six unconfirmed shared CPU grants can delay a ready 8-CPU queue head. In #1692 the owner decided to abandon a grant after 120 seconds without confirmation.

## What changes

- Record the deadline and restore an unconfirmed grant's job to the queue under a new attempt number.
- Stage the setting off until the coordinator can use the runner's proof (#1763).
- Add the runner's advertised, optional close-and-report verb and reject new launches past the grant's deadline.

## Impact

- Host configuration, shared CPU admission, coordinator observation and the admission model.
