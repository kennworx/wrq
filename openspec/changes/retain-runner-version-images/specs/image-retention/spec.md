## ADDED Requirements

### Requirement: Sweep obsolete runner version images by identity

After readiness the runner SHALL use its existing background image sweep to consider local version tags that match the image's `wrq.version` label and carry managed runner-image labels for its own host and runner container name. It SHALL retain the running version, the previous two distinct numeric version orders, newer versions, the launcher's selected version, rollback protection, versions still present in the state volume, configured references and their engine-resolved image IDs, container-used images and active claims. Volume builds SHALL follow their existing directory retention rule. Runner version images SHALL NOT be removed by tag by automatic retention.

#### Scenario: The tag moves after the final inspection
- **WHEN** an obsolete single-tag image's tag moves to an unlabelled image after the final inspection
- **THEN** a non-forced delete addresses only the previously inspected image ID and does not remove the replacement or its tag

#### Scenario: Two tags point to an obsolete runner image
- **WHEN** an otherwise eligible runner image has multiple tags
- **THEN** the automatic sweep keeps it and logs the count and total inspected size of obsolete multi-tag runner images
- **AND** automatic deletion is out of scope because Docker has no identity-conditional untag; the operator runs the documented one-time cleanup on a quiescent engine

#### Scenario: An updated launcher starts a service
- **WHEN** the launcher spawns a runner service from the state volume or its own image
- **THEN** it reports the selected version in its log and in the child's `WRQ_LAUNCHER_VERSION` environment

#### Scenario: The launcher identity is missing
- **WHEN** an older launcher does not report its selected version
- **THEN** runner version images and volume builds are kept and the service explains the skip
