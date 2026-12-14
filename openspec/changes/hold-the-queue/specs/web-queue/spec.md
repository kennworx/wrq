## ADDED Requirements

### Requirement: The page holds and releases the queue

The page header SHALL have an icon button next to the host config button, with the accessible name
and tooltip "Hold the queue", and "Release the queue" while the queue is held. Holding SHALL ask
first, in the page, with the words "No new job starts. Running jobs continue." and an optional
reason; releasing SHALL be one click with no question. While the queue is held, every page SHALL
show a banner across the top saying "Queue held since TIME: N running, M waiting across all hosts",
the reason if one was given, and a Release button; every queued job SHALL say "queue held" first as
what it waits for, whatever else it lacks, and the Hosts page SHALL mark every host.

#### Scenario: Hold with a reason
- **WHEN** a user selects "Hold the queue" and confirms with the reason "deploying 3f2a9c1"
- **THEN** the page calls `POST /api/queue/hold` with that reason and shows the banner with it

#### Scenario: Release
- **WHEN** the queue is held and a user selects Release in the banner or in the header
- **THEN** the page calls `POST /api/queue/release` at once, without asking

#### Scenario: A queued job that also lacks memory
- **WHEN** the queue is held and a queued job lacks memory
- **THEN** the Queue card says "queue held" for it, not "for memory"

### Requirement: The banner shows the drain

While the queue is held, the banner SHALL also say when the hosts are idle at the latest ("Hosts idle
within TIME") and list each running job with how long it has run against its cap and the time left, or
say that nothing is running and a restart loses no job. The page SHALL ask for it only while the queue
is held, and the banner SHALL say nothing of it until it has the answer.

#### Scenario: Two running jobs
- **WHEN** the queue is held and a job has run 5 minutes of 45 and another 55 of 60
- **THEN** the banner says "Hosts idle within 40m00s" and lists both with their time left
