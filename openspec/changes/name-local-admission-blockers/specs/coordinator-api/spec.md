## ADDED Requirements

### Requirement: Local service admission obstacles

The combined service SHALL consider otherwise eligible jobs on the first due pass if outstanding attempt calls prevent maintenance from starting. In subsequent passes it SHALL suppress starts and polls, but allow at most one control call per job while attempts are still draining. Control retries resume after maintenance. It SHALL reserve the idle slot for exclusive maintenance once those calls drain.

#### Scenario: Fitting pool job with due maintenance

- **WHEN** an 8-CPU job fits the eight remaining CPUs of a 16-CPU tests pool, tests and lent loads are below the admission thresholds, and maintenance first becomes due but cannot start while an attempt call is outstanding
- **THEN** the next pass admits the job if its images are ready or do not require preparation

#### Scenario: Service operation prevents an otherwise eligible local admission

- **WHEN** maintenance has the idle slot or an otherwise eligible job must wait for image preparation, an image cleanup fence or a runner version switch
- **THEN** the queue, job page and Hosts view SHALL report the same service obstacle instead of generic admission, and Hosts SHALL retain the resource figures
