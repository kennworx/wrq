## ADDED Requirements

### Requirement: Forgejo labels name an image

A host config's `forgejo` table SHALL accept `job_image`, the image the labels announced for a registration in the connections format run a task in (`<label>:docker://<job_image>`), and SHALL default to `docker.io/library/node:lts-trixie`. A config or snapshot written before the key existed SHALL still read.

#### Scenario: No image by default

- **WHEN** the `forgejo` table sets no `job_image`
- **THEN** it is `docker.io/library/node:lts-trixie`

#### Scenario: An image is given

- **WHEN** the `forgejo` table sets `job_image = "img:1"`
- **THEN** the configured label image is `img:1`
