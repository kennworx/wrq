## ADDED Requirements

### Requirement: Read the history of TLA runs

The coordinator SHALL list the runs of one project, job and configuration, newest first, over
HTTP and as the `runs` verb of the CLI's `--json`, without reading any level series. It SHALL keep
only the runs that match each filter given among outcome, completeness, engine and comparability.
It SHALL flag each run comparable when its spec hash and its configuration hash equal the
reference's, where the reference is the spec and configuration hash the request gives (a hash left
out is not compared) or, when it gives none, the hashes of the newest run, and it SHALL name the
reference in the reply. It SHALL return one run's level series only when asked for that run, and
refuse a run that is unknown or whose series was dropped by retention.

#### Scenario: A spec edited between runs

- **WHEN** a fixture spec ran twice and, after an edit, a third time, and a client lists the key's
  runs with the first run's spec hash as the reference
- **THEN** the three runs come back, the edited one flagged not comparable and the others comparable

#### Scenario: Filters

- **WHEN** a client lists a key's runs with `outcome`, `complete`, `engine` or `comparable`
- **THEN** only the runs matching all of the given filters are listed

#### Scenario: A series on demand

- **WHEN** a client asks for a listed run's series
- **THEN** it receives that run's level series, and asking for an unknown run is refused
