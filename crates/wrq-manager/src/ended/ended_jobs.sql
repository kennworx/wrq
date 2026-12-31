CREATE INDEX ended_jobs_project_ended ON ended_jobs(
    project, ended_ms DESC, id, name, kind, outcome, host, cpus, memory_bytes, branch, worktree
);
CREATE INDEX ended_jobs_outcome_ended ON ended_jobs(
    outcome, ended_ms DESC, id, project, name, kind, host, cpus, memory_bytes, branch, worktree
);
