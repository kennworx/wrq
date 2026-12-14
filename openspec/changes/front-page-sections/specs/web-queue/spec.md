## ADDED Requirements

### Requirement: Running card
The front page SHALL show a Running card, with its count, of the running and stopping jobs and
no other. It SHALL always be shown and say that nothing is running when it is empty, keeping its
height. Each job SHALL be a row with its name, spec, project, the last two parts of its worktree,
short id, kind and size; its host and CPU ids with its memory; its time, and for a TLA or Quint
job the cap and its distinct, generated and queued states, rate per minute and estimate with the
level; and the job's controls as icon buttons that ask for confirmation as the job page does.

#### Scenario: Running jobs
- **WHEN** a TLA job and container jobs run
- **THEN** each is a row of the Running card, the TLA job's row showing its states, rate, estimate and level, and no ended, queued or held job is in it

#### Scenario: Nothing runs
- **WHEN** no job is running
- **THEN** the Running card says that nothing is running

### Requirement: Page header
The header SHALL show the name, tabs for Hosts and Ended jobs, the free memory of the hosts, the time of
the last successful poll and, at its right end, an icon-only button for the host config (accessible name
and tooltip "Host config"). The host config SHALL NOT be a labelled tab. There SHALL be no History tab
and no `/history` page, and no path SHALL redirect to another.

#### Scenario: Open a tab
- **WHEN** a user selects a header tab
- **THEN** the page opens that view and the tab is marked current

#### Scenario: Open the host config
- **WHEN** a user selects the Host config button
- **THEN** the page opens `/config` and the button is marked current

### Requirement: Queue card
The front page SHALL show a Queue card, with its count, of the jobs that wait (state queued or
held) and no other, first in line first. Each job SHALL be a row with its position, the same job
cell as the Running card, its expected length (a TLA or Quint job's size, in the glossary's words),
how long it has waited and what it waits for (the hold's reason, or the hosts' waiting reasons: with several hosts each non-blank reason named with its host, as `<reason> on <host>`). A
priority SHALL show in the job cell only when it differs from the default of the job's kind. With
no waiting job the card SHALL say that the queue is empty, keeping its height.

#### Scenario: Waiting jobs
- **WHEN** queued and held jobs exist beside running, frozen, paused and ended ones
- **THEN** the Queue card lists the queued and held jobs by position with their wait reasons, and no other

#### Scenario: Empty queue
- **WHEN** no job waits
- **THEN** the Queue card says that the queue is empty

### Requirement: Frozen and paused card
The front page SHALL show a Frozen and paused card, with its count, of the frozen and paused jobs
and no other, using the job cell and the row's controls. It SHALL be hidden when there is none.
The front page's cards SHALL be in the order Running, Frozen and paused, Queue. An ended job SHALL be in no card of the front page.

#### Scenario: Frozen and paused jobs
- **WHEN** a job is frozen and another is paused
- **THEN** the card lists both; with neither, the card is not shown

### Requirement: Ended jobs page
The page `/ended`, which the coordinator serves like the other pages, SHALL list the jobs that have
ended, whatever their outcome, newest first, ten to a page, each page read from the API with `limit` and `offset`, with the count in its header. Each job
SHALL be a row with the job cell of the Running card; its outcome as a badge, with its exit code
when the API sends one, and under it the explanation: the job's note, led by `as expected` (and the API's `expected` text after a colon) for a
passed TLA or Quint job and by a few words for an unexpected result, a timeout or an out-of-memory
end; its duration with its host and CPU ids; for a TLA or Quint job its distinct states and depth;
its end time with how long ago it was; and buttons for the job's chart (a TLA or Quint job only)
and log. The page SHALL show the range of the rows shown out of the total, the page out of the
pages, and previous and next buttons that stop at the first and last page. It SHALL show no full
job id and no absolute path. A job that stops running SHALL appear on it without a reload.

#### Scenario: Ended jobs with their outcomes
- **WHEN** a passed container job, a failed job with a note, a passed TLA job with a note and a job that ended with an error have ended
- **THEN** the page lists them newest first, each with its outcome badge and its explanation, and no running or waiting job

#### Scenario: Paging
- **WHEN** twenty-three jobs have ended
- **THEN** the page shows `1-10 of 23` and `page 1 of 3`, next shows `11-20 of 23`, the last page shows `21-23 of 23` with next disabled, and previous on the first page is disabled

#### Scenario: A job stops running
- **WHEN** a running job ends while the page is open
- **THEN** the list is read again and the job is the first row, with no reload

#### Scenario: A reload of the page
- **WHEN** a user opens or reloads `/ended`
- **THEN** the coordinator serves the page and the list is read once, after the first poll of the jobs

## MODIFIED Requirements

### Requirement: Hosts, history and config
The page SHALL show each host's CPU allocations, lending, free memory and queued jobs' waiting reasons. It SHALL show finished jobs on the Ended jobs page, one job to a row with its duration. It SHALL display the loaded host config and load time read-only.

#### Scenario: Inspect a waiting job
- **WHEN** a user opens hosts and the ledger
- **THEN** the page shows each CPU's job or free status, borrowed CPUs and each queued job's waiting reason
