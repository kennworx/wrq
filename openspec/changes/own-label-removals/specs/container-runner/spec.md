## ADDED Requirements

### Requirement: Removal is bounded by the owner's label
A runner SHALL remove, stop or otherwise act on a container, network, volume or image of a job only after
the object's own inspected labels carry this runner's instance id (`wrq.runner`), host and job, however it
was listed. This holds for the orphan sweep, for a job's cleanup and for the lookups of a job's containers.
An object with no wrq label, an object of another runner, an object of a job that is not the one being
cleaned and a legacy object without `wrq.runner` SHALL NOT be touched. A script that removes a Docker
object SHALL likewise check, on the inspected object, the label of its own owner.

#### Scenario: A job is cleaned up
- **WHEN** a job ends and the Docker listing returns its objects together with another tenant's, another
  runner's and legacy objects
- **THEN** only the objects carrying this runner's id, host and job are removed

#### Scenario: A sweep meets objects that are not its own
- **WHEN** the host holds objects with no wrq labels, another runner's objects and legacy objects
- **THEN** the sweep removes none of them, even when the listing returns them
