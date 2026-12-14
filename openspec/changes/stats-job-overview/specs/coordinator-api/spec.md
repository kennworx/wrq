## ADDED Requirements

### Requirement: Stats job overview
`GET /api/stats` SHALL return `overview` alongside the unchanged `names` breakdown. The overview SHALL use the same window, project, kind and outcome filters as `names`. Each overview row SHALL carry a non-null Stats `project`. The overview SHALL contain one row per nonempty job group, with the same aggregate columns as `names` and `latest_job` set to the id of the job that ended last in the group.

#### Scenario: Same job name in different projects
- **WHEN** two Stats projects each have a `gate` container job in the result
- **THEN** `overview` has a `kind: container` row with `name: gate` for each Stats `project`, while `names` still groups them together

#### Scenario: Model checks in different configurations
- **WHEN** TLA and Quint jobs from multiple projects and configurations match the filters
- **THEN** each project and kind has one overview row with `name`, `declared_gib`, `peak_max_gib`, `peak_median_gib`, `peak_p95_gib` and `ratio` set to null, while retaining the other aggregates

#### Scenario: Forgejo CI project names
- **WHEN** Stats includes Forgejo CI jobs
- **THEN** their Stats project is `<repository name> ci` without the owner if any retained job of the repository has a known name, or `repo-<id> ci` otherwise
- **AND** the `project` filter and its choices use the same names as the overview

#### Scenario: Project filter excludes all jobs of a group
- **WHEN** the project filter excludes all jobs of a group
- **THEN** `overview` omits that group rather than reporting a zero-run row
