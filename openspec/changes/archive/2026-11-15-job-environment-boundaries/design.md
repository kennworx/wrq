## Decisions

Clear `Job.job_file` only in the public copy, preserving the internal serialized declaration.
Use metadata-only debug formatting for Job and Submission so Request, Response and State do
not reveal the raw TOML, including env in unselected jobs or comments. No TOML rewriting or
secret-value matching is needed.

Reserve all `DOCKER_*` names plus `HOME` and `PATH`: these can change Docker's endpoint,
configuration or executable selection. Refuse them by name without printing their values.
Check at job-file parsing and again before Compose spawning, because old saved attempts bypass
the declaration parser. Keep runner-owned Docker selection authoritative throughout the lifecycle.

Regression tests use Coordinator::handle status/list responses, Request/State Debug, durable
reopen, JobFile parsing and recovered Runner Compose calls. No alternate daemon is contacted.
