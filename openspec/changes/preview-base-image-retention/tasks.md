## 1. Preview declared base image retention

- [x] Configure the newest versions to keep and preview candidates off the coordinator loop on a single host or a pool host.
- [x] Fail closed for unknown live image references; reject `--min-age` and refuse apply before Docker work.
- [x] Cover retention, apply refusal, and responsive status and lease renewal with Fake Docker; document operator usage.
