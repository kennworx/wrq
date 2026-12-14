## Decisions

Name Rust threads at spawn, Tokio's blocking threads at runtime construction, and the service's calling thread through Linux procfs. tiny_http does not expose a naming option: start its listener on a short-lived named thread, so its listener and connection pool inherit the name on Linux. Keep names within the kernel's 15-byte limit, including the forge suffix of a poller.
