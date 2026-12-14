## ADDED Requirements

### Requirement: Publish an owned declared base image alias

After building a new declared base image version, wrq SHALL move `localhost/<name>:current` only if it is absent or its image carries `wrq.managed=true` and `wrq.alias.project` matching the submitting repository's Git-origin identity (host and full repository path, not the display basename). Submissions without this identity SHALL build only the version. The published alias's image SHALL carry both labels. `wrq-job` is reserved, and cache hits do not move aliases. Forgejo workflows may name the alias as their container image after publication. Workflow alias use is not declared to wrq; on an ownership conflict wrq SHALL warn in the build log and in the submitting job's diagnostic rather than reject the build. The warning SHALL identify the existing owner or say that no owner is recorded.

The client-supplied identity prevents accidental alias collisions between cooperating clients; it does not authenticate clients or stop deliberate impersonation.

There SHALL be one alias-publishing runner per Docker engine. A second runner SHALL leave the version usable but report the rule and the documented claim recovery step. The durable engine claim identifies the publisher, which SHALL serialize updates with a process-held lock per alias in its own state. The lock releases on exit, so a restart or replacement with the same state needs no manual handover. If runner state is lost or replaced, the operator ensures the old publisher cannot publish again, then clears the claim with `docker volume rm wrq-base-image-alias-publisher` on that engine.

#### Scenario: First publication and owner update

- **WHEN** a project builds a version and the alias is absent or owned by that project
- **THEN** the alias points to the newly built version and a workflow naming it uses that version

#### Scenario: An existing alias belongs to someone else

- **WHEN** the alias is unmanaged, has no owner label, or names a different project
- **THEN** the alias stays unchanged, the build succeeds with its version tag, and the build log warns about the conflict
