## Context

The switch readiness watch runs beside startup and can expire while startup is blocked. The ledger is not necessarily available then.

## Decisions

Record each step before its work, in process memory, and log it with elapsed milliseconds since coordinator startup began. A bounded queue sends lines to a separate thread that appends to `startup.log` in the state directory. The separate sink preserves capacity in the service's existing stderr pipe. Record image retention scheduling, migration, vacuum, and version-history import separately from their neighboring steps.

Keep the existing live switch deadline. On expiry, write the failed marker before offering the reason to the logger. Give a healthy sink at most 20 ms to emit the reason before exec; a blocked sink cannot prevent rollback. A unit restart still gets the startup logs; this change does not add a launcher deadline.
