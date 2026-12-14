## MODIFIED Requirements

### Requirement: Clean up a stopped Forgejo task

The runner SHALL label the job, service and docker-action containers a Forgejo one-job's runner creates for its task with `wrq.managed=true`, `wrq.component=ci-task`, `wrq.job` and `wrq.runner`, and SHALL find them by those labels. The step container of a `uses: docker://` step gets no such label; the runner SHALL remove it too when it is named for a task and attached to the job's network, but only labelled containers' mounts make a volume removable. When the one-job ends it SHALL remove those containers, then each of the two named volumes (`<random>` and `<random>-env`) that a labelled container mounted, unless a container outside the labelled set still mounts it. It SHALL never remove a bind mount, an anonymous volume, a volume of another task or of an unlabelled container, nor the tools volume. When the task may remain claimed it SHALL report the volumes removed and, for those retained, their names, creation times and mounting containers, except the tools volume, which it leaves without naming.

#### Scenario: A one-job is killed

- **WHEN** the one-job stops after creating labelled task containers and their volume pairs
- **THEN** the runner removes the labelled containers and their volume pairs and leaves another task's labelled containers and volumes and every unlabelled container and volume

#### Scenario: A volume is also mounted by an unlabelled container

- **WHEN** a volume of a labelled task container is also mounted by a container without the task's labels
- **THEN** the runner leaves it and reports its name, creation time and mounting task container in the job log

#### Scenario: Cleanup is interrupted

- **WHEN** the runner restarts during task cleanup
- **THEN** it resumes the saved cleanup without reporting the same cleanup twice

#### Scenario: A failed task mounted the tools volume

- **WHEN** a task fails and its labelled containers mounted the tools volume
- **THEN** the volume remains and the cleanup report does not name it
