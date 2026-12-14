## ADDED Requirements

### Requirement: A job's networks, volumes and containers are removed at every ending
A job's cleanup SHALL remove the job's containers, networks and volumes at every ending, in the code path that
settles its outcome (passed, failed, cancelled, timeout, oom, an error or a crash found at the next start). It SHALL
also remove those its own processes made under its run label: the objects whose inspected labels say
`wrq.managed=true` and `wrq.ci.run=<the job's id>`. It SHALL never remove a persistent volume, an object of another run and an object
that does not carry both labels, however the daemon lists.

#### Scenario: A CI job is cancelled while its tests hold a network
- **WHEN** a job whose tests created a network labelled with the job's id as `wrq.ci.run` ends cancelled or by timeout
- **THEN** that network is removed with the job's own, and `docker network ls --filter label=wrq.managed=true` lists none of the job's networks

#### Scenario: The listing returns other runs' objects
- **WHEN** the daemon lists objects labelled `wrq.ci.run` of other runs, a persistent volume and an unmanaged object with the job's id
- **THEN** none of them is removed
