## MODIFIED Requirements

### Requirement: Clean up a stopped Forgejo task

The runner SHALL label the job, service and docker-action containers a Forgejo one-job's runner creates for its task with `wrq.managed=true`, `wrq.component=ci-task`, `wrq.job` and `wrq.runner`, and SHALL find them by those labels. It SHALL also remove a `uses: docker://` step container when it is named for a task and attached to the attempt's network. The runner SHALL leave named task volumes in place when it cannot prove the current volume is the instance that belonged to the task. A mount, a pair of names or a matching Docker creation timestamp SHALL NOT establish volume instance identity. It SHALL never remove a bind mount, an anonymous volume, a volume of another task or of an unlabelled container. When the task may remain claimed it SHALL report the volumes removed and, for those retained, their names, creation times and last known mounting task containers.

#### Scenario: A one-job is killed

- **WHEN** the one-job stops after creating labelled task containers and their unlabelled volume pairs
- **THEN** the runner removes the task containers but leaves volumes without current ownership proof, including the unlabelled pairs

#### Scenario: A volume is also mounted by an unlabelled container

- **WHEN** a volume of a labelled task container is also mounted by a container without the task's labels
- **THEN** the runner leaves it and reports its name, creation time and last known mounting task container in the job log

#### Scenario: A saved name has been reused

- **WHEN** cleanup resumes and the current unmounted volume at a saved name has the same creation timestamp as the saved instance
- **THEN** the runner leaves the volume in place and does not report it as deleted

#### Scenario: Cleanup is interrupted

- **WHEN** the runner restarts during task cleanup
- **THEN** it resumes the saved cleanup without reporting the same cleanup twice
