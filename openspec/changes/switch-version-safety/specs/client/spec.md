## ADDED Requirements

### Requirement: Version check prints the facts a switch relies on

`wrq version --check` SHALL print, as one line of JSON, the protocol version and the ledger schema of the build, and exit 0.

#### Scenario: A runner asks a binary what it is

- **WHEN** `wrq version --check` is run
- **THEN** it prints `{"protocol":<n>,"ledger_schema":<n>}` and exits 0
