# HTTP control transport measurement

Slice 630-4, 2026-11-23, Linux x86-64, wrq client built from `fa182889`. Five
consecutive calls per verb and transport, elapsed wall time in milliseconds:

| Verb | HTTP (ms) | Exec (ms) |
| --- | --- | --- |
| cancel | 22.6, 21.5, 24.7, 21.6, 20.8 | 9.1, 7.2, 6.4, 8.4, 8.3 |
| priority | 18.6, 20.0, 22.3, 22.4, 26.4 | 6.5, 9.1, 5.6, 5.7, 6.4 |
| pause | 19.7, 19.7, 22.7, 21.0, 18.9 | 5.1, 4.6, 3.9, 3.6, 4.2 |
| resume | 19.0, 19.4, 19.0, 14.7, 15.8 | 4.0, 4.0, 4.4, 4.7, 6.0 |
| queue hold | 18.9, 18.9, 15.4, 14.7, 19.0 | 4.1, 4.1, 3.7, 4.8, 3.8 |
| queue release | 14.5, 16.1, 15.4, 15.2, 15.0 | 5.5, 6.0, 4.3, 5.7, 5.9 |
| reload | 17.4, 17.8, 18.7, 16.2, 14.4 | 3.9, 3.7, 3.6, 3.4, 3.4 |

The client ran as a separate process for every call. Both transports received the same
successful, empty response envelope: HTTP from a local Python server and exec from a local
`docker` shell substitute. The server and substitute did not execute coordinator controls.
Calls were sequential on the same host, with no added load; HTTP was measured before exec
for each verb. The command inputs were `cancel fixture`, `priority fixture 42`, `tla pause
fixture`, `tla resume fixture`, `queue hold --reason maintenance`, `queue release` and
`reload`. The client used a loopback URL for HTTP and an empty URL for exec.

**These are fixture timings, not live runner or Docker-over-SSH timings.** They do not
measure the proxy, network, Docker daemon, coordinator work or loaded-host performance and
cannot establish the owner's sub-second goal in production. The Manager will take live
numbers after deployment; the owner's running runner was not changed for this measurement.

For `time wrq submit` on a container job, the five-call local fixture measurements are in
[!702](https://git.pve.local/sergey/wrq/pulls/702): HTTP 0.201–0.232 s, exec 0.111–0.128 s.
They are not model-check submission or live-runner measurements. For model checks,
`model_submit_http_exec_output_exit_parity` checks output and exit codes over both transports,
including repeated submissions and refusals; it is a parity test, not a timing benchmark.
