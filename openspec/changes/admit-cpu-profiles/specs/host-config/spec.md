## ADDED Requirements

### Requirement: CPU profile admission settings

The host config SHALL accept `admit_by_history.cpu_profile`, default false, and `cpu_profile_horizon_secs`, default 600 and positive. Enabling the profile switch SHALL require `admit_by_history.cpu = true`. The host config API SHALL expose both settings.

#### Scenario: Profile switch requires CPU history
- **GIVEN** `cpu_profile` is true and `cpu` is false
- **WHEN** the host config is loaded
- **THEN** it is refused with an error naming the required CPU switch

#### Scenario: Default horizon
- **GIVEN** the host config omits the profile settings
- **WHEN** the config is loaded
- **THEN** profile admission is off and its horizon is 600 seconds
