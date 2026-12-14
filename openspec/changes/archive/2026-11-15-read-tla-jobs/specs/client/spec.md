## MODIFIED Requirements

### Requirement: Submit project sources
The client SHALL find .wrq.toml through the nearest parent up to the git root, support -f and
record repository name, worktree and optional WRQ_AGENT. For container jobs it SHALL append
command arguments after -- and archive git tracked and nonignored untracked files, then apply
Docker ignore rules including negation and recursive globs. For TLA jobs it SHALL package only
model inputs with deterministic metadata, submit each configuration with its content id, and
accept --size. The host SHALL enforce archive size and extraction boundaries.

#### Scenario: Submit twice deliberately
- **WHEN** two container submissions have identical inputs
- **THEN** they have different job ids and share the stored content archive

#### Scenario: Submit identical model inputs
- **WHEN** two TLA submissions have identical inputs, checking options and engine identity
- **THEN** they have the same content id

### Requirement: Foreground ownership
Run SHALL renew a durable lease; an expired lease SHALL cancel its job. Interrupting run SHALL
cancel it; interrupting wait SHALL never cancel it. Progress SHALL be printed on stderr with a
wrq: prefix once per configured interval (default one minute). The host SHALL refuse run for TLA
and Quint by default and direct the caller to submit and wait; host config MAY disable refusal.

#### Scenario: Restart the coordinator
- **WHEN** a run client reconnects before its two minute default grace expires
- **THEN** its lease is renewed and the job continues

#### Scenario: Foreground model checking
- **WHEN** run selects a TLA job and host policy uses the default refusal
- **THEN** it refuses with advice to use submit and wait
