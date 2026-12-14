## ADDED Requirements

### Requirement: Settable CI slots, inside a CPU set
`just ci` SHALL admit `WRQ_CI_SLOTS` concurrent runs (default 2, `0` meaning no limit), later
runs waiting first in, first out. The image build and the recipe container SHALL be confined to the
CPU set `WRQ_CI_CPUSET` (default `16-31`); `WRQ_CI_CPUS` remains the CPU quota and the
Cargo/nextest concurrency.

#### Scenario: three runs start together with two slots
- **WHEN** `WRQ_CI_SLOTS` is unset and three runs start while none holds a slot
- **THEN** the first two hold slots 1 and 2, the third waits at position 1 and starts when one ends

#### Scenario: containers carry the CPU set
- **WHEN** a run launches its container or builds the image
- **THEN** it is created with `cpuset` / `--cpuset-cpus` equal to `WRQ_CI_CPUSET`
