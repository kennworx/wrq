# forgejo-ci-cleanup Specification

## Purpose
Remove the labelled task containers and the runner's volume pair after a Forgejo one-job ends, and report what stays.
## Requirements
### Requirement: Clean up a stopped Forgejo task

The runner SHALL label the job, service and docker-action containers a Forgejo one-job's runner creates for its task with `wrq.managed=true`, `wrq.component=ci-task`, `wrq.job` and `wrq.runner`, and SHALL find them by those labels. The step container of a `uses: docker://` step gets no such label; the runner SHALL remove it too when it is named for a task and attached to the job's network, but only labelled containers' mounts make a volume removable. When the one-job ends it SHALL remove those containers, then each of the two named volumes (`<random>` and `<random>-env`) that a labelled container mounted, unless a container outside the labelled set still mounts it. It SHALL never remove a bind mount, an anonymous volume, a volume of another task or of an unlabelled container. When the task may remain claimed it SHALL report the volumes removed and, for those retained, their names, creation times and mounting containers.

#### Scenario: A one-job is killed

- **WHEN** the one-job stops after creating labelled task containers and their volume pairs
- **THEN** the runner removes the labelled containers and their volume pairs and leaves another task's labelled containers and volumes and every unlabelled container and volume

#### Scenario: A volume is also mounted by an unlabelled container

- **WHEN** a volume of a labelled task container is also mounted by a container without the task's labels
- **THEN** the runner leaves it and reports its name, creation time and mounting task container in the job log

#### Scenario: Cleanup is interrupted

- **WHEN** the runner restarts during task cleanup
- **THEN** it resumes the saved cleanup without reporting the same cleanup twice

### Requirement: Label task containers with their Forgejo source

The one-job config SHALL add `wrq.source.repo_id`, `wrq.source.project`, `wrq.source.commit`, `wrq.source.run` and `wrq.name` to task containers for the source fields known at admission. The project uses `repo-<id>` until resolved; unknown or empty values are omitted. These labels are a snapshot at start: later resolution updates the job record and views, not existing containers. The ownership labels used for cleanup remain unchanged.

#### Scenario: Source resolution has completed before admission

- **WHEN** the resolved project, short commit, run number and workflow job name are known as a Forgejo job starts
- **THEN** its task containers carry those source labels and retain the unchanged cleanup labels

#### Scenario: Source resolution is pending at admission

- **WHEN** a Forgejo job starts before its repository and run metadata resolve
- **THEN** its task containers carry the repository id, `repo-<id>` project and known workflow job name, omit unknown commit and run labels, and keep their cleanup labels
- **AND** later resolution updates the record and views without relabelling those containers
