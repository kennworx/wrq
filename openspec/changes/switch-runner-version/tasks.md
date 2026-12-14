## 1. Version switch

- [x] Versions in `versions/<version>/wrq`, compared by the numbers in their names; the layout in one function.
- [x] `reload` and SIGHUP find a newer executable version; the reply names it.
- [x] The service drains as on SIGTERM and `exec`s the new binary in the same process, handing over its listening socket.
- [x] The new version takes the handed-over socket and logs the version it runs.
- [x] Tests: ordering, selection, the verb and SIGHUP, adoption of the socket, an in-place switch with no failing request, and a Docker test that a container job and a TLA job survive it and a submission during it is queued.
- [x] The operator guide, the glossary and the coordinator API note say how it works and what is left to steps 3 and 4.
