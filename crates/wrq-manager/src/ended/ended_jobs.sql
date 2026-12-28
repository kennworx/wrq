ALTER TABLE ended_jobs ADD COLUMN project TEXT;
ALTER TABLE ended_jobs ADD COLUMN name TEXT;
ALTER TABLE ended_jobs ADD COLUMN kind TEXT;
ALTER TABLE ended_jobs ADD COLUMN outcome TEXT;
ALTER TABLE ended_jobs ADD COLUMN ended_ms INTEGER;
ALTER TABLE ended_jobs ADD COLUMN host TEXT;
ALTER TABLE ended_jobs ADD COLUMN cpus INTEGER;
ALTER TABLE ended_jobs ADD COLUMN memory_bytes INTEGER;
ALTER TABLE ended_jobs ADD COLUMN branch TEXT;
ALTER TABLE ended_jobs ADD COLUMN worktree TEXT;

-- Cover both queries: looking up the table row can read overflow pages of its JSON payload.
CREATE INDEX ended_jobs_project_ended ON ended_jobs(
    project, ended_ms DESC, id, name, kind, outcome, host, cpus, memory_bytes, branch, worktree
) WHERE kind IS NOT NULL;
CREATE INDEX ended_jobs_outcome_ended ON ended_jobs(
    outcome, ended_ms DESC, id, project, name, kind, host, cpus, memory_bytes, branch, worktree
) WHERE kind IS NOT NULL;
CREATE INDEX ended_jobs_pending ON ended_jobs(kind) WHERE kind IS NULL;

-- The legacy save still writes only id and json. Never expose a stale projection after an edit.
CREATE TRIGGER ended_jobs_unproject AFTER UPDATE OF json ON ended_jobs
WHEN NEW.kind IS NOT NULL
BEGIN
    UPDATE ended_jobs SET project=NULL, name=NULL, kind=NULL, outcome=NULL, ended_ms=NULL,
        host=NULL, cpus=NULL, memory_bytes=NULL, branch=NULL, worktree=NULL WHERE id=NEW.id;
END;
