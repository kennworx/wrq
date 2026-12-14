## Why
Issue #32 connects the existing ledger and container runner to the agents' command line on one
host. Submissions and attempts must survive clients and coordinator restarts.

## What changes
Add a SQLite store behind a storage trait, a single coordinator service, versioned JSON verbs
over Docker exec, git/dockerignore source archives, and run/submit/wait/status/ls/cancel.

## Non-goals
Multiple hosts, Postgres, TLA/Quint execution, the web page and Forgejo CI remain later work.
