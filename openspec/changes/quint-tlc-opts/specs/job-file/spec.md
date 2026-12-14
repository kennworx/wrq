## ADDED Requirements
### Requirement: Quint checker options
A Quint declaration MAY set `tlc_opts`, a list of strings with the TLA kind's meaning. The only allowed option SHALL be `-deadlock`; the list SHALL be sorted and deduplicated, and any other entry, or a value that is not a list of strings, SHALL refuse the job file.

#### Scenario: A Quint job sets tlc_opts
- **WHEN** a Quint declaration sets `tlc_opts = ["-deadlock", "-deadlock"]`
- **THEN** the declaration holds `["-deadlock"]`
- **AND** a declaration without the field holds an empty list

#### Scenario: An option that is not allowed
- **WHEN** `tlc_opts` names `-simulate`
- **THEN** the job file is refused
