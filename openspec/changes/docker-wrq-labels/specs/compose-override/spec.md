## ADDED Requirements

### Requirement: Job resources carry the wrq labels
Beside the job id and host, the override SHALL give every service, network and volume it labels, and each
service's build, `wrq.managed=true` and `wrq.component=job`. The runner SHALL add `wrq.created`, the creation
time in Unix milliseconds (UTC), to the same objects and to the builds. The labels of an object that exists
already, and so is not declared, SHALL NOT change.

#### Scenario: A job with a build, a named volume and an anonymous volume
- **WHEN** the override of a job is made and stamped by the runner
- **THEN** its service, the default network, the declared volume and the replaced anonymous volume carry
  `wrq.managed=true`, `wrq.component=job`, `wrq.created`, `wrq.job` and `wrq.host`
- **AND** the service's build carries `wrq.managed`, `wrq.component`, `wrq.created` and the image labels
