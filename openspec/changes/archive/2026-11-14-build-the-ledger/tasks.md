## 1. Host config

- [x] 1.1 Parse memory and duration units
- [x] 1.2 Parse and validate the host config (CPU lists, memory, sizes with defaults)

## 2. Ledger

- [x] 2.1 Job model: kinds, sides, sizes, the submitted request
- [x] 2.2 CPU choice, contiguous ids preferred
- [x] 2.3 Submit with the missing-field, duplicate and never-fits refusals
- [x] 2.4 Admission: priority and first in first out, skip-ahead, home CPUs and lending, memory fit
- [x] 2.5 Finish, withdraw and reload

## 3. Tests

- [x] 3.1 Rule tests: priority, first in first out, skip-ahead, lending, memory fit, reload
- [x] 3.2 A many-jobs run that checks no CPU is shared and neither CPUs nor memory are passed
