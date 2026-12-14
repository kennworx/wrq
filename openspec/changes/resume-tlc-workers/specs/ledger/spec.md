## ADDED Requirements
### Requirement: A TLC resume holds its checkpoint's CPUs
A resume from a TLC checkpoint SHALL ask the ledger for the checkpoint's CPU count, with its size's memory (or the memory override) and `may_borrow`. A resume naming a size whose CPU count differs on the checkpoint's host SHALL be refused in words that name the size that fits, or `without --size` when none does, and SHALL leave the job paused.

#### Scenario: Resume at another size
- **WHEN** a TLC checkpoint written with 4 workers is resumed with `--size medium` (8 CPUs)
- **THEN** it is refused with "this TLC checkpoint can only continue with 4 workers; resume with --size small, and --timeout for a longer cap or --memory for more memory"

#### Scenario: Left at a bigger size
- **WHEN** a job an earlier resume left at medium is resumed without `--size` from a 4-worker TLC checkpoint
- **THEN** it holds 4 CPUs and medium's memory
