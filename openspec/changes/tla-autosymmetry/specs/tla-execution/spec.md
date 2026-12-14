## ADDED Requirements
### Requirement: tlx honors the automatic symmetry setting
The runner SHALL put the effective TLA automatic symmetry setting in the supervisor request. The supervisor SHALL pass `-noautosymmetry` to tlx exactly when the setting is false. An omitted request field SHALL mean true. The job page SHALL name the setting on the checker line when it is false. A runner that relies on the image's supervisor SHALL refuse to start a tlx request with the setting disabled, rather than risk ignoring it.

#### Scenario: Disabled for this configuration
- **WHEN** a tlx TLA configuration starts with `autosymmetry = false` and the runner installs its own supervisor
- **THEN** tlx receives `-noautosymmetry` and the job page shows automatic symmetry off

#### Scenario: Image supervisor could ignore the opt-out
- **WHEN** a tlx request disables automatic symmetry but the runner relies on the image's supervisor
- **THEN** the runner refuses it before creating a container and names the required runner-installed supervisor

#### Scenario: Older request
- **WHEN** a tlx request does not carry the setting
- **THEN** tlx starts without `-noautosymmetry`
