## ADDED Requirements

### Requirement: Runner versions have display labels separate from their identities

The runner page, `wrq version`, `wrq version --runner`, `wrq status --runner`, deploy verdicts and the startup `running version` line SHALL display a recognized commit-bearing version as the crate version followed by `-g` and the first seven commit characters. Legacy or unrecognized names SHALL be displayed verbatim. The page SHALL expose the full version in a tooltip; `wrq version --runner --long` SHALL print full names. Directories, manifests, markers, comparisons, version records and HTTP fields SHALL keep full names.

#### Scenario: A built version has a full commit

- **WHEN** the runner displays `0.1.0-1796441027-g4855e7211f14b1c2db633666ea90c59d4983d0a0`
- **THEN** the visible label is `0.1.0-g4855e72` and the long view still shows the full name

#### Scenario: Multiple builds share a history label

- **WHEN** Updates history displays distinct timestamped builds with the same short label
- **THEN** the history labels include a build timestamp suffix or, if that still leaves a collision, display the full names

#### Scenario: A deploy diagnostic contains a version path

- **WHEN** a deploy failure reports a path containing the full version name
- **THEN** the verdict preserves that path while shortening its separately reported running version
