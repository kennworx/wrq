## ADDED Requirements
### Requirement: What a resume keeps and what it takes
A resume SHALL keep from its checkpoint the search state, the running time the cap counts, the level series, a Quint job's emitted files and, for TLC, the fingerprint and the worker count that wrote the checkpoint. It SHALL take from its size, or from `--memory` and `--timeout`, the memory and the time cap, and for tlx the workers: one per CPU it holds. TLC recovers only with the threads that wrote its checkpoint, refusing more and miscounting with fewer, so a TLC resume SHALL run with the checkpoint's worker count.

#### Scenario: TLC left at a bigger size
- **WHEN** a TLC job an earlier resume left at big, with a checkpoint written by 4 workers, is resumed without `--size`
- **THEN** it runs with 4 workers on the 4 CPUs it holds, with big's memory and cap and the checkpoint's fingerprint

#### Scenario: tlx resumed at a bigger size
- **WHEN** a tlx job checkpointed with 4 workers is resumed with `--size big`
- **THEN** it runs one worker per CPU big holds
