## Why

Continue #1743 with #1811: serve client wait on the opt-in private listener without parking an HTTP thread.

## What changes

- Mount only the existing generated `clientWait` GET operation.
- Keep legacy wait, the 250 ms observation bound, and the generated reply codec. Leave lease, replay and deployment routing unchanged.

## Impact

Affected capability: `client`. No TypeSpec or generated output changes.
