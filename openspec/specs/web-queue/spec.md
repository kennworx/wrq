# web-queue Specification

## Purpose
Provide a web view of the queue, jobs, logs and host resources.

## Requirements

### Requirement: Queue and job page
The coordinator SHALL serve a page that polls and displays the queue and each job's details, steps and resource history.

#### Scenario: Open a job
- **WHEN** a user selects a job in the queue
- **THEN** its details, steps, resources and log are displayed

#### Scenario: Inspect the queue on a phone
- **WHEN** a user opens the queue at 360 or 390 CSS pixels wide
- **THEN** the header fits in two rows with disk details available on demand, the Running table shows job, CPU or model states, and time without sideways scrolling, and the page leaves room for the bottom safe area

### Requirement: Windowed log view
The page SHALL display retained output in bounded windows with live follow, line navigation, server-side search, stream identification and raw downloads.

#### Scenario: Inspect a long log
- **WHEN** a user scrolls through a log of 500,000 records
- **THEN** the page retains only a small cache of windows and renders the visible rows with a margin

#### Scenario: Inspect a step
- **WHEN** a user selects a step whose start is retained
- **THEN** the log moves to that step's first line

#### Scenario: A job finishes between polls
- **WHEN** a queued or running job becomes ended or paused
- **THEN** the viewer refreshes the retained output

#### Scenario: A new attempt keeps the job URL
- **WHEN** the job's attempt number changes
- **THEN** the viewer discards the previous attempt's output and tail position

### Requirement: Hosts, history and config
The page SHALL show each host's CPU allocations, lending, free memory and queued jobs' waiting reasons. It SHALL show finished jobs with project, worktree, kind, outcome and time filters, duration and peak memory. It SHALL display the loaded host config and load time read-only.

#### Scenario: Inspect a waiting job
- **WHEN** a user opens hosts and the ledger
- **THEN** the page shows each CPU's job or free status, borrowed CPUs and each queued job's waiting reason

#### Scenario: Find a finished job
- **WHEN** a user filters history
- **THEN** the page shows matching finished jobs with duration and peak memory
