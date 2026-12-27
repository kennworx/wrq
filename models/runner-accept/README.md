# Runner socket accept, backpressure, and drain

Bounded protocol model of `wrq_core::RunnerAcceptState` and the async
`runner.sock` accept loop in `crates/wrq-coordinator/src/runners/runner_service.rs`.

Models burst arrivals (`pending`), bounded concurrency (`LIMIT = 3`),
backpressure deferral when full, immediate listener close on shutdown,
clean draining of all in-flight blocking tasks, and `runner.sock` removal
after drain.

| Invariant | Checked contract |
| --- | --- |
| `inv_bounded_concurrency` | In-flight requests stay within `0..=LIMIT`. |
| `inv_listener_closed_on_stop` | Once shutdown starts, the listener is closed. |
| `inv_no_dispatch_while_stopping` | A `Dispatch` never happens while stopping or with the listener closed. |
| `inv_defer_only_when_full_or_stopping` | A `Defer` happens only when `inFlight == LIMIT` or shutdown started. |
| `inv_clean_drain` | `drained` holds only when `stopping`, `!listenerOpen`, and `inFlight == 0`; `runner.sock` is removed only after drain. |

## Counterpart mapping

| Quint action or rule | Implementation counterpart |
| --- | --- |
| `connectionArrived` | `RunnerAcceptState::step(AcceptEvent::ConnectionArrived)` + `accept_until_stopped` (`runner_accept.rs`, `runner_service.rs`) |
| `requestFinished` | `FinishGuard::drop` → `RunnerAcceptState::step(AcceptEvent::RequestFinished)` (`runner_service.rs`, `runner_accept.rs`) |
| `stopRequested` | `AcceptLoop::stop_and_join` → `RunnerAcceptState::step(AcceptEvent::StopRequested)` (`runner_service.rs`, `runner_accept.rs`) |
| `removeSocket` | `fs::remove_file(path)` after `accept_loop.stop_and_join()` (`runner_service.rs`) |

Run `just models-check` for typechecking, fixed-seed simulation, and four
directed traces (`quint test models/runner-accept/runner-accept.qnt --backend=typescript`).
