## Context
The job file already travels with the selected configuration. Keep it as the source of truth rather than accepting another copy of this setting in submit metadata.

## Decisions
- Resolve the configuration's override together with size, engine and timeout. Check the effective engine and setting for each configuration at file read.
- Copy the setting into the supervisor request at expansion, using a true deserialization default for older requests. Only tlx gets the flag. Refuse the opt-out before container creation if the runner relies on the image's supervisor, which may predate the field. Quint and the TLA content manifest are unchanged.
- Derive the detail API field from the saved declaration and selected configuration. Omit it unless automatic symmetry is off, so default and older responses show no opt-out.
