# Design

- Keep typed TLA declarations and content identity in wrq-core; collect files in the client.
- Carry over tlcq job.rs and id.rs with sibling tests. Tar paths are model/*.tla,
  lib/<index>/*.tla and model/job.cfg. Owners, modes, times and ordering are fixed.
- Configurations are explicit nonempty `cfgs`, strings or tables with name, optional size,
  engine and timeout. Job defaults apply first; submit --size wins. Undeclared sizes use the
  last finished duration for the project and job name, times `history_factor` (default 1).
  `model_dir` defaults to `.`. Configuration names are unique within each job, including across
  engines; rejecting duplicates makes the selected declaration unambiguous before submission.
- Read expected failure from leading configuration comments as tlcq does; absence means pass.
  `tlc_opts` accepts only -deadlock and is sorted/deduplicated before hashing.
- Advertise `[tla]` policy through a `capabilities` verb: `refuse_run` defaults true,
  `max_bytes` defaults 16 MiB, `max_entries` defaults 2000, optional `tlx_rev` and
  `jar_version`. Missing engine identity refuses submission rather than inventing a cache key.
  #55 will supply identities from the built engine image.
- Each configuration is one submission and prints one id. Persist the TLA description with the
  job. Cache only Passed and Failed outcomes, scoped by content id; queued/running submissions
  coalesce. A noncacheable ended job with that id is requeued on a new submission.
  References preserve every submitting source's scope, as tlcq's record entries do. Each reference
  also records its last submission time. Scoped listing and latest-job cancellation use that time; coalescing or
  resubmitting content does not change the original job's timestamp or ledger order. Older stored
  references without a timestamp fall back to the job's original submission time.
- Add selective ledger admission so the service can leave TLA jobs queued without bypassing
  the existing ledger's resource and size rules. #55 removes this execution restriction.
- Keep tlcq's line manifest, with validated spec names, safe paths and allowlisted options;
  hash file bytes separately. Expectations are covered by the configuration's file hash.
  Config names, source paths, size, timeout and priority do not change what is checked.
