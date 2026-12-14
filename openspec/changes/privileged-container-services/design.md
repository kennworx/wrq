## Context

The owner's 2026-11-15 decision on #84 requires both declarations. Submission
previously queued container jobs without inspecting their Compose project.

## Goals / Non-Goals

Implement both consent checks before queueing, including inherited privilege and
started sidecars, and show the accepted services in CLI status. This step does not
execute a privileged container or add the ruex-shaped database example.

## Decisions

Use `privileged = true` beside the main service's resources and inside each sidecar
table. Keep the service names as a set in the checked declaration. Use a top-level
host `allow_privileged = false` switch, defaulted for old configs and snapshots.

Read privilege as a boolean scalar through the existing Compose `extends` resolver.
Expand YAML merge defaults before reading privilege. Refuse residual nested service
merge keys rather than treating a hidden privilege declaration as false.
Reject nonboolean privilege, including interpolation, because submission must decide
without consulting the runner environment. Inspect only the services the job starts.
Require literal `extends.file` and `extends.service` selectors, including shorthand
`extends`. Reject any `$` before resolving an inherited file: Compose interpolation
or escaped dollars could otherwise choose a different file or service than the reader.
Unpack the archive before validation and queue only after both consents pass.
Keep the actual privileged service names in a defaulted durable/public field;
public status must not recover them from the private raw declaration.

The existing Compose override continues pinning and limiting every service, with
no exception for privilege. Those settings are cooperative: privileged containers
can step outside both limits.

## Risks / Trade-offs

Submission now reads Compose files and refuses malformed or missing files earlier.
Existing synthetic queue fixtures must include their declared Compose file.
New status fields are additive; old durable jobs default to no privileged services.

## Migration Plan

Existing host and job files keep privilege off. Operators must explicitly enable
the host switch as well as declare each privileged service in the job file.

## Open Questions

None for step 1. Step 2 supplies the Docker-backed example and proof.
