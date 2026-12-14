## ADDED Requirements
### Requirement: Stats page
The Stats tab, next to Ended jobs, SHALL open `/stats`. The overview SHALL show job groups from `overview` with runs, pass/fail/other, declared and peak memory (general jobs only), declared and peak CPUs, median and 95th percentile running time, median queue wait, a short coloured verdict (general jobs only), and Waste. Each group SHALL link to its details. The project, kind, outcome and window filters (1 hour, 24 hours, 7 days, all) SHALL reread `/api/stats`, as SHALL a change in the polled count of ended and paused jobs.

TLA and Quint details SHALL show the full `names` table for their kind. It SHALL include runs, counts by outcome (including pauses and cap stops separately), declared and largest, median and 95th percentile peak memory, their ratio (declared over largest peak), declared and peak CPUs, median, 95th percentile and largest running time, the cap, median and 95th percentile queue wait, and Waste. Model names SHALL link to their latest run. General job details SHALL show all figures from the matching `overview` row and link to its latest run.

Every table column SHALL sort, descending first for numbers and ascending first for text, with missing values last. General overview rows and model details SHALL sort by descending Waste by default. The detail pages SHALL show the full verdict and its rules in order: out of memory needs the next size (a container job, a larger memory declaration); all runs stopped at their cap need a longer cap or a bounded model; where twice the largest peak rounded up to whole GiB is below the declaration, that lower declaration is suggested; otherwise the declaration is sized about right. Without a memory reading no memory verdict is given.

#### Scenario: Default order and a sort
- **WHEN** the overview has several general jobs
- **THEN** they follow the model rows in descending Waste order until the reader chooses another column

#### Scenario: A verdict
- **WHEN** a name declared 8 GiB and never peaked above 1.3 GiB
- **THEN** its detail verdict reads "declared 8 GiB, peak never above 1.3 GiB: could declare 3 GiB"

#### Scenario: A job name
- **WHEN** a user selects a job name
- **THEN** the group's details open, or the latest run when selecting a name in the model details
