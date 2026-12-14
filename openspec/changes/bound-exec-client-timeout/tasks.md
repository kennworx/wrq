## Implementation

- [x] Report the exec deadline without entering the reconnect window and kill a local exec process group that ignores TERM.
- [x] Leave a Job whose foreground wait reached an exec deadline subject to its existing lease.
- [x] Retry supported reads over configured HTTP once, without replaying writes.
- [x] Cover the deadline and show snapshot reads answer over HTTP and the Unix socket while the coordinator loop is blocked.
