## ADDED Requirements

### Requirement: Record image provenance at build time

The runner SHALL sample local IDs for Dockerfile `FROM` and Compose service-image references before launch, outside the combined admission guard. It SHALL record observed base IDs and receipt-backed outputs with source project, job, attempt or prepared build scope, role, and first and last observation time. Base observations are advisory; a missing row SHALL NOT establish that an image was unused. The additive table SHALL NOT change deletion behavior in this step.

#### Scenario: A job builds from a local base

- **WHEN** a job builds from a locally resolved image
- **THEN** the runner records the base ID and reference before the build and records an output ID only when the build itself supplies an immutable output receipt

#### Scenario: Compose creates a container from an output tag

- **WHEN** Compose creates a container from a tag without supplying a build-scoped receipt
- **THEN** the container's backing ID is not recorded as build output, even if the service declared a build

#### Scenario: The engine leaves an image without a receipt

- **WHEN** an intermediate image has no build-scoped receipt or the runner stops before recording the result
- **THEN** the runner does not infer output provenance from labels, mutable tags or engine inventory changes
