## Why

Continue #1743 with #1817: serve foreground lease renewal on the opt-in private listener.

## What changes

- Mount only the existing generated `clientLease` POST.
- Reuse legacy authorization, renewal and wire behavior. Leave the legacy listener, wait, replay and deployment routing unchanged.

## Impact

Affected capability: `client`. No TypeSpec or generated output changes.
