## ADDED Requirements
### Requirement: Automatic symmetry in TLA job files
A TLA job SHALL accept the boolean `autosymmetry`, defaulting to true. A configuration table MAY override the job's value. The setting SHALL NOT affect the content id. A job file SHALL be refused if a configuration selects Java TLC and its effective setting is false; the error SHALL name the key and engine.

Turn it off only when the log says `Optimizations: symmetry ...` and a run with it off finds the same number of distinct states. On membership `Log`, both runs found 13,544,139 distinct states and median CPU time fell from 391 s to 259 s. Leave it on when it merges states, as on Keeper.

#### Scenario: Configuration overrides the job
- **WHEN** a TLA job specifies `autosymmetry = false` and one configuration specifies `autosymmetry = true`
- **THEN** that configuration keeps automatic symmetry and the other configurations inherit false

#### Scenario: TLC has no automatic symmetry
- **WHEN** a configuration's effective engine is TLC and its effective `autosymmetry` is false
- **THEN** reading the job file refuses it with an error naming `autosymmetry` and `tlc`

#### Scenario: Execution-only setting
- **WHEN** the same model and engine are submitted with and without automatic symmetry
- **THEN** both have the same content id
