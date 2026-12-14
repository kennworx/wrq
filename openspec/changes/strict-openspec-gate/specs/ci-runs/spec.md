## ADDED Requirements

### Requirement: The gate validates the specs strictly
`just gate` and `just ci gate` SHALL run `openspec validate --all --strict` as the gate step `openspec`, with the
OpenSpec CLI at the version of `just/deps/openspec.version` installed in the CI image at build time. The step SHALL fail,
and never be skipped, when the CLI cannot be found or when no spec and no change was validated, and a failed
step SHALL show each invalid item's issues as error lines beneath it.

#### Scenario: A spec is invalid
- **WHEN** a spec or change fails strict validation
- **THEN** the `openspec` step and the gate fail, and the report names the item, the issue's path and message

#### Scenario: The CLI is missing
- **WHEN** `openspec` is not on the path of the gate
- **THEN** the step fails with an error that says so
