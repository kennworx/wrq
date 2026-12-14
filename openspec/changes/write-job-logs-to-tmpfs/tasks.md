## 1. Bounded engine logs

- [x] Add the fixed host mount and per-service Compose logging override.
- [x] Remove log files at teardown and sweep orphans during maintenance.
- [x] Fall back to json-file on an engine refusal.
- [x] Cover logging, teardown, cancel, restart and fallback with FakeDocker.
- [x] Parse the optional log directory and use it for the runner mount.
- [x] Charge the engine log ceiling to the memory reserve and publish it in the host view.
- [x] Record the optional final log file size in the job record and view.
