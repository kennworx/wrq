The coordinator owns a Unix socket and the SQLite connection. Short vm requests proxy JSON
between stdin/stdout and that socket. One event loop serializes queue mutations. Admission is
committed before a separate thread starts the compose project, allowing observation of other
attempts during builds. On restart, admitted jobs recover existing attempts; a missing attempt
ends error, never resubmits. SQLite commits the ledger, source and results together.

Clients upload gzip tar archives stored by SHA-256, with a configurable compressed and expanded
size limit. The job file text is sent separately so an explicit file need not be in the tree.
Runner logs gain durable monotonic sequence numbers for polling/reconnect cursors. A fresh wait
starts at zero. Foreground submissions carry a renewable lease and an id chosen before submission,
so a lost submit response can be retried without creating a second job. Only run renews the lease;
wait does not change it. SIGINT/SIGTERM cancel run; wait leaves the job alone.
