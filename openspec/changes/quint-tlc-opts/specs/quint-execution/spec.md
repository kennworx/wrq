## ADDED Requirements
### Requirement: Pass the declared checker options
The supervisor SHALL give the selected checker the job's `tlc_opts`. Without `-deadlock` a model that ends in a state with no step SHALL end unexpected with the checker's `Error: Deadlock reached.`, which is the checker's own default. With `-deadlock`, which TLC and tlx both take to mean "do not check for deadlock", a state with no step SHALL NOT be an error. A violated invariant or temporal property SHALL still fail the job, and `must_fail` SHALL still match only the property it names. Each option SHALL be part of the content id; an absent field and an empty list SHALL be one job.

#### Scenario: A model ends in a deadlock without the option
- **WHEN** the checker reports `Error: Deadlock reached.` for a job without `tlc_opts`
- **THEN** the result is unexpected and the error is kept in the facts

#### Scenario: A model ends in a deadlock with the option
- **WHEN** `tlc_opts` is `["-deadlock"]`
- **THEN** the checker is given `-deadlock` once and the model passes

#### Scenario: An invariant is violated with the option
- **WHEN** `tlc_opts` is `["-deadlock"]` and the checker reports `q_inv_<Name>` violated
- **THEN** the result is unexpected and the facts name the invariant

#### Scenario: The options change
- **WHEN** an otherwise identical job sets `tlc_opts = ["-deadlock"]`
- **THEN** it has a different content ID, and one with `tlc_opts = []` has the ID of one without the field
