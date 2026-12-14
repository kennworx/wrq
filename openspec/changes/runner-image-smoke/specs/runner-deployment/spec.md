## ADDED Requirements

### Requirement: Queued runner image smoke check

The repository SHALL provide an opt-in queued check that builds the committed tree with the runner Dockerfile and pinned bases. The check SHALL leave the ordinary gate, running runner and generic job image alias unchanged. The job's records SHALL preserve the build or smoke failure and timing, and cleanup SHALL be limited to its own resources.

#### Scenario: Check a committed runner image

- **WHEN** an operator queues the runner image smoke check from a checkout with local edits
- **THEN** the job builds the committed tree and checks the release executable, built UI assets and generated manifest in the runtime image

#### Scenario: A runtime check or a build command fails

- **WHEN** the image build fails or a required runtime artifact is missing or invalid
- **THEN** the job does not pass and retains the failing command's diagnostics without switching the runner
