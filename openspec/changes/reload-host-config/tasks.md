## 1. Host config reload

- [x] The `reload` verb reads the service's host config file, parses it whole and gives it to the ledger; a refusal leaves the ledger as it was.
- [x] SIGHUP does the same, commits the ledger and logs the result.
- [x] `wrq reload` sends the verb and prints `host config reloaded`.
- [x] Tests: the ledger takes new CPU lists for later admissions, refusals by line and by rule, a missing file, no file, the commit; Docker tests that a running job's container is untouched and that SIGHUP applies.
- [x] The operator guide and the coordinator API note say how to reload.
