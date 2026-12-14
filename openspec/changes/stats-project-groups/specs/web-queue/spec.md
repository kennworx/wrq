## ADDED Requirements

### Requirement: Stats project groups

The Stats overview SHALL group model checks by project and kind and general jobs by project and job name. Forgejo CI SHALL use the repository name without its owner, followed by ` ci`, as its Stats project.

#### Scenario: Compare projects

- **WHEN** multiple projects have finished model checks in the selected window and filters
- **THEN** each project's TLA and Quint runs appear in separate rows by kind, with no model or configuration split and no memory figures
- **AND** the default order is project, then descending Waste, and the columns can be sorted

#### Scenario: Filter Forgejo CI jobs by repository

- **WHEN** Stats groups jobs or offers or applies a project filter
- **THEN** a repository's CI runs use the name known from any retained job of that repository, or `repo-<id> ci` if none knows it
- **AND** the CI project is separate from the agent-submitted project of the same repository name

#### Scenario: Open a project's model details

- **WHEN** a reader follows a TLA or Quint row or directly opens `/stats/tla/<project>` or `/stats/quint/<project>` with an encoded project segment
- **THEN** the existing names table uses the project and kind from the path
- **AND** the reader can return to the overview with its original filters and window
