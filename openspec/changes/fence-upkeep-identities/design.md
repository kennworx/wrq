Use inventory as a list of candidates, not as permission to delete. At removal, take the attempt fence and check live state. For a Docker volume, take the name fence as well and check its current owner before removal. Project claims and Compose creation serialize on the volume names they may reuse. The short-lived registry lock is not held across Docker or filesystem operations.

Socket and engine-log paths are keyed by attempt; scratch also protects project-directory operations against empty-parent removal. Keep the service's existing exclusion for explicit image cleanup and version switches. This change does not alter the order of admission and periodic upkeep.

An uncertain volume removal leaves the name reserved for the rest of the runner process. An explicit daemon in-use refusal is settled and does not reserve it. Teardown cannot report cleaned or release backing directories while a reserved volume still belongs to the attempt. Start diagnostics omit the resolved name. Startup recovery cannot restore a lost in-memory reservation.

#1844 adds a SQLite store in the runner state root for reservation records, independent of any attempt directory. It retains the name, the supplied owner evidence and the reservation time. A store-assigned generation distinguishes reservations even when that data repeats. It does not change the live fence or connect it to Docker. A later #1791 slice can persist under the name fence before sending removal and refuse to send it on a failed write. Unchanged owner evidence alone does not prove there is no pending daemon removal.

#1849 reads existing reservation names before opening the runner and checks them at the same name fence as live reservations before project claim or Compose attachment. Missing old state adds no holds; an unreadable store prevents opening the runner. The restored names only affect starts in this slice; removal and settlement are unchanged.

A saved Forgejo mount and creation time do not identify the current volume: some engines round timestamps to seconds. Retain unproved task volumes and report the mount history without claiming deletion.
