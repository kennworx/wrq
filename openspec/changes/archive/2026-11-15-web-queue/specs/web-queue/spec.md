## ADDED Requirements

### Requirement: Queue and job page
The coordinator SHALL serve a page that polls and displays the queue and each job's details, steps and resource history.

#### Scenario: Open a job
- **WHEN** a user selects a job in the queue
- **THEN** its details, steps, resources and log are displayed

### Requirement: Windowed log view
The page SHALL display retained output in bounded windows with live follow, line navigation, server-side search, stream identification and raw downloads.

#### Scenario: Inspect a long log
- **WHEN** a user scrolls through a log of 500,000 records
- **THEN** the page retains only a small cache of windows and renders the visible rows with a margin

#### Scenario: Inspect a step
- **WHEN** a user selects a step whose start is retained
- **THEN** the log moves to that step's first line
