## ADDED Requirements

### Requirement: TLA progress panel
The job page of a TLA or Quint job SHALL show a progress panel with the counters (distinct,
generated, queue, depth), a curve of distinct states and queue over running time drawn from the
job's level series, the estimate or the reason it is withheld, the job's size with its time cap and
how much of it the running time has used (across resumes), and, at a pause, the probe's verdict. A coarse (TLC) resolution SHALL be
flagged in the panel and on the curve. A job with no level yet SHALL say so. A series of thousands
of levels SHALL be thinned to a bounded number of points before drawing. The panel SHALL leave a
marked slot for the comparison with earlier runs.

#### Scenario: A running check
- **WHEN** a user opens the page of a running TLA job with a level series
- **THEN** the panel shows its counters, the curve and the estimate, and its size with the cap

#### Scenario: A coarse series
- **WHEN** the latest level of the series is flagged coarse
- **THEN** the panel flags the resolution as coarse and draws the curve dashed

#### Scenario: No levels, or a very long series
- **WHEN** the job has reported no level yet, or has thousands of levels
- **THEN** the panel says no level was reported, or draws at most a few hundred points and stays responsive

#### Scenario: A paused job
- **WHEN** the job is paused at its cap
- **THEN** the panel shows the probe's queue percentage, growth and whether more time is likely needed
