## ADDED Requirements

### Requirement: Preview declared base image retention

The system SHALL preview retention on a single host or a selected pool host without deleting images. The preview SHALL consider only managed job-base-image versions, keep the newest `[images] keep_base_versions` per name (default 3), and keep alias targets and images in use by any existing container. If a queued, running, or stopping job has unknown image references, the coordinator SHALL show no removal candidates and explain why. Docker inventory and runner preview RPCs SHALL run off the coordinator loop. Base image mode SHALL reject explicit `--min-age` and SHALL refuse `--yes` before Docker work.

#### Scenario: Older base image versions are eligible

- **WHEN** the operator previews a host without live jobs whose image references are unknown
- **THEN** the preview lists eligible old versions without deleting them, retaining the newest versions, alias targets and images used by containers

#### Scenario: A queued Compose job can name an old version

- **WHEN** the operator previews while a queued job's Compose references are not known
- **THEN** the preview explains why it lists no removal candidates

#### Scenario: Applying retention is unavailable

- **WHEN** the operator requests `wrq images prune --base-images --yes` on a single host or a pool
- **THEN** the request is refused before Docker work and explains that apply awaits #1156
