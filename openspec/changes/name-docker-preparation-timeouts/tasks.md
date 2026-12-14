## 1. Report and retry bounded Docker preparation

- [x] Name the bounded Docker call and its deadline without printing sensitive arguments.
- [x] Retry an idempotent preparation call once and mark the retry in the runner journal.
- [x] Cover a successful retry and two consecutive timeouts using fake Docker.
