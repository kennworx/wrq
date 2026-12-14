## Decisions

- The hold is a field of the state that already decides admission: `Ledger` for a single host,
  `Pool` for a pool (whose host ledgers hold reservations only). Each guards its own admission
  (`Ledger::admit_matching`, `Pool::admit_next`), so a host that joins or comes back cannot open a
  held queue, and the coordinator's snapshot carries the hold through every restart.
- Holding a held queue keeps the first hold's time and reason; releasing a free queue is not an
  error. Both make a retry after a lost reply harmless.
- Thawing an unfrozen job is not an admission: a frozen job asked to run again does, held or not.
- `status` writes the held note to stderr, as it does for `recovering`, so `--json` output stays
  one array.
