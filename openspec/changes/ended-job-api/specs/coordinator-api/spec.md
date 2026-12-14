## ADDED Requirements
### Requirement: Ended job records and history paging
Every job record SHALL carry `exit_code`, the code of a job whose outcome is `failed` and null for any other, and `expected`, the text of the violation a TLA or Quint check expected (`<property> is violated`, or `a deadlock is reached`; a Quint job names the property its job file declared in `must_fail`, not the checker's generated `q_inv_<name>`) when the check passed against such an expectation, and null otherwise. `GET /api/history` SHALL answer `{total, jobs}`: `jobs` the matching ended jobs, newest end first and the id breaking a tie, cut by the optional unsigned integers `offset` (default 0) and `limit` (default: all); `total` the number of jobs the filters match, before the cut. A `limit` or `offset` that is not an unsigned integer SHALL be refused with 400.

#### Scenario: A failed job
- **WHEN** a job ended with outcome `failed` and exit code 3
- **THEN** its record in `/api/jobs` and `/api/history` has `exit_code` 3
- **AND** a job that passed has `exit_code` null

#### Scenario: A check passed against an expected violation
- **WHEN** a TLA job whose configuration says `must fail Safety` ended `passed`
- **THEN** its record has `expected` "Safety is violated"
- **AND** a job that expected a clean pass, or ended `unexpected`, has `expected` null

#### Scenario: A page of the history
- **WHEN** three ended jobs match and `limit=2&offset=2` is asked
- **THEN** `jobs` holds the oldest one and `total` is 3
- **AND** an `offset` past the end gives no jobs and the same `total`
