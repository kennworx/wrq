## ADDED Requirements

### Requirement: Job controls for model-checking jobs

The coordinator SHALL accept the verbs `pause`, `freeze`, `unfreeze`, `hold` and `release` with the
protocol version, for a TLA or Quint job; the HTTP side SHALL offer the same operations as
`POST /api/jobs/:id/{pause,resume,freeze,unfreeze,hold,release}`, and resume SHALL take the overrides
of `wrq tla resume` as its JSON body. A container job SHALL refuse them all, naming the verb and that
only cancel and priority apply; a control the job's state does not allow SHALL be refused too, and
HTTP SHALL answer 409 with the reason. Repeating a control whose effect is still in place SHALL not fail, nor an unfreeze of a running job that is not frozen; a control the state no longer allows, such as a pause after the job paused, SHALL be refused. The
decision and the ledger change SHALL commit before the reply, and the service SHALL bring the runner
to the wanted state afterwards. A frozen job SHALL have state `frozen` and a held job `held`, with
the reason, in the HTTP record, `status`, `ls` and `--json`.

#### Scenario: A container job refuses
- **WHEN** a client asks to pause, freeze or hold a container job
- **THEN** the request is refused and the job is unchanged

#### Scenario: The page and the CLI do the same
- **WHEN** the same control is sent as an HTTP request and as the CLI's verb
- **THEN** the jobs end in the same state
