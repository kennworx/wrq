## Approach

The fake engine is a shell script installed as the packaged job's `tlx` with the pinned `just/deps/tlx.rev`,
run by `wrq exec --engines` inside the TLA image. The test drives `Runner::poll` and
`Coordinator::observed` as the service does, sends only facts after the acknowledged sequence,
and restarts the runner mid-run to report every fact again. Everything the test creates carries the
`wrq.host` label and is removed by it.
