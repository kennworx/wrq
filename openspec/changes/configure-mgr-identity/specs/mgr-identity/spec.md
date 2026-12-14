## ADDED Requirements

### Requirement: Optional trusted peer configuration

The coordinator SHALL accept optional top-level `[mgr]` and `[[peers]]` entries in the pool file. Without them, loading SHALL preserve existing behavior and the allowlist SHALL be empty.

#### Scenario: Invalid peer configuration

- **WHEN** a peer's public key is malformed, repeats a parsed public key, or its accept policy is rejected by the pool accept policy parser
- **THEN** startup refuses the configuration and identifies the offending line

### Requirement: Private mgr identity

The coordinator SHALL create the configured mgr identity file on first startup with permissions `0600` and SHALL reuse it on subsequent starts. The private key and its file path SHALL NOT appear in logs, status, or HTTP responses.

#### Scenario: Inspect the existing identity

- **WHEN** the operator runs `wrq mgr id --pool POOL_FILE` with a configured and initialized mgr
- **THEN** the command prints only the public endpoint ID without modifying the key

#### Scenario: Malformed private key file

- **WHEN** the configured private key file cannot be interpreted as an identity
- **THEN** startup refuses it, identifies the configuration line, and does not expose its contents or replace it
