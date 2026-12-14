## ADDED Requirements

### Requirement: Stats job group navigation

The URL SHALL determine the Stats filters and window, including when navigating Back or Forward. Links from the overview SHALL carry the filters and window of the displayed rows, even while a new answer is pending.

#### Scenario: Compare job groups

- **WHEN** the selected filters and window include TLA, Quint and general jobs
- **THEN** the compact overview table fits at 1440 px without sideways scrolling

#### Scenario: Open job details

- **WHEN** a reader follows a job group link or opens its URL directly
- **THEN** `/stats/tla` and `/stats/quint` show the full job names table for the requested kind
- **AND** `/stats/job/<project>/<name>` uses separately URI-encoded segments, escaping empty and dot segments so they survive URL normalization, and shows that group's full figures, verdict rules and latest run link
- **AND** each details page links back to the overview with the same filters and window
