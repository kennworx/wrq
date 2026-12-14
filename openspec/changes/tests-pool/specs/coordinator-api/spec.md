## ADDED Requirements

### Requirement: Records show the tests pool

A job record SHALL carry `pool_size`, the size in CPUs of the tests pool the job was admitted into, and null for a job pinned to CPU ids (whose `cpu_ids` it lists; a pool job lists none). A host record SHALL carry `tests_pool` with the pool's `cpus`, its `size`, the CPUs `used` by the running jobs in it, and those `jobs` with their declared CPUs. The `size` follows the host's current config (after a reload that resizes the pool, `used` is still the sum of the shares admitted before it). The pool's CPUs SHALL be held by no job one by one in the host's `cpus` and SHALL NOT be listed in `free_cpus`: what is free in the pool is `size` less `used`. For older clients, the server SHALL write the deprecated constant `mode: "limit"` in tests and lent pool views, in the pool shares of running and frozen admissions, and in the config pool view. New clients SHALL ignore the marker; it SHALL NOT determine allocation or display.

#### Scenario: A job in the pool

- **WHEN** a 1-CPU container job is admitted into a two-CPU pool
- **THEN** its record has `cpu_ids` empty and `pool_size` 2, and the host record's `tests_pool` has `size` 2, `used` 1 and the job

#### Scenario: A busy pool has no free CPU ids

- **WHEN** a 1-CPU job runs in a pool of two CPUs
- **THEN** `free_cpus` lists neither CPU and `tests_pool` has `used` 1 of `size` 2

#### Scenario: A job saved with exclusive CPU IDs

- **WHEN** a saved job was admitted to exclusive CPU IDs
- **THEN** its job record still lists those IDs with a null `pool_size`, independent of the current pool
