## ADDED Requirements

### Requirement: Declared base images for container jobs

A container job with `tools = false` SHALL be able to select a named `[images.<name>]` Dockerfile relative to its job tree using `image = "<name>"`. wrq SHALL derive the version from the Dockerfile bytes (including ARG defaults) and the literal local COPY and ADD inputs. It SHALL support shell and JSON forms, continued instructions, chown and chmod flags, and stable directory traversal, including local inputs of COPY and ADD instructions declared as ONBUILD triggers. The version and build SHALL use the same uploaded context: root `.dockerignore` and `.containerignore` and the selected Dockerfile's `.dockerignore` companion are omitted, not applied again. COPY from a stage or external image contributes the Dockerfile text, not the other image's bytes. A remote ADD contributes its URL, but remote bytes are not versioned; projects can bump a literal ARG default or change a copied file. Globs and variable sources are a follow-up when a real Dockerfile needs them.

#### Scenario: Invalid image inputs are refused at submit

- **WHEN** the job names an unknown image, its Dockerfile is missing, or a local COPY or ADD source cannot be resolved literally (such as a glob, variable or heredoc)
- **THEN** submission fails with a diagnostic naming the declaration or file and, for a source error, its Dockerfile line

#### Scenario: Changing an input changes the version

- **WHEN** a copied file or a literal ARG default changes
- **THEN** the derived version changes
- **AND** changing only an unrelated file does not change the version

#### Scenario: Jobs share a missing image before admission

- **WHEN** multiple jobs request the same missing version on one host
- **THEN** they share one image build with the host's build quota and no build timer
- **AND** they wait with `building image` without holding their job quota
- **AND** cancelling a requester does not stop the build
- **AND** on success the main service uses the versioned image with no wrq installer requirement
- **AND** the image carries `wrq.managed=true`, `wrq.component=job-base-image` and `wrq.pin=<version>`

#### Scenario: A transient failure can be retried

- **WHEN** a shared build fails
- **THEN** its waiting jobs end with `image build failed:` and the last 50 lines of its build log
- **AND** a missed initial or subsequent readiness reply does not change the generation a job joined while its host pin is retained
- **AND** a new submission can retry the build and later jobs reuse the image once present
