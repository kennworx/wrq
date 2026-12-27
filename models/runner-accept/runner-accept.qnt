// Bounded protocol model of `wrq_core::RunnerAcceptState` and the async
// `runner.sock` accept loop in `runner_service.rs`.
//
// Models burst arrivals, bounded concurrent request dispatch (`LIMIT`),
// backpressure deferral when full, immediate listener close on shutdown,
// clean draining of all in-flight blocking tasks, and socket removal after drain.
// Abstracts socket I/O and blocking execution; checks safety invariants and
// directed traces.
module runner_accept {
  pure val LIMIT = 3
  pure val MAX_PENDING = 6

  var inFlight: int
  var pending: int
  var stopping: bool
  var listenerOpen: bool
  var drained: bool
  var socketRemoved: bool
  var lastAction: str

  pure def canAcceptState(stop: bool, open: bool, active: int): bool =
    not(stop) and open and active < LIMIT

  action init = all {
    inFlight' = 0,
    pending' = 0,
    stopping' = false,
    listenerOpen' = true,
    drained' = false,
    socketRemoved' = false,
    lastAction' = "Init",
  }

  // Clients connect to runner.sock in a burst while the listener is open.
  action enqueueBurst(count: int): bool = all {
    listenerOpen,
    count >= 1,
    pending + count <= MAX_PENDING,
    pending' = pending + count,
    inFlight' = inFlight,
    stopping' = stopping,
    listenerOpen' = listenerOpen,
    drained' = drained,
    socketRemoved' = socketRemoved,
    lastAction' = "Enqueued",
  }

  // `RunnerAcceptState::step(AcceptEvent::ConnectionArrived)`
  action connectionArrived: bool = {
    val dispatch = canAcceptState(stopping, listenerOpen, inFlight)
    all {
      pending > 0,
      pending' = if (dispatch) pending - 1 else pending,
      inFlight' = if (dispatch) inFlight + 1 else inFlight,
      stopping' = stopping,
      listenerOpen' = listenerOpen,
      drained' = drained,
      socketRemoved' = socketRemoved,
      lastAction' = if (dispatch) "Dispatch" else "Defer",
    }
  }

  // `RunnerAcceptState::step(AcceptEvent::RequestFinished)`
  action requestFinished: bool = {
    val nextInFlight = inFlight - 1
    val nextDrained = not(listenerOpen) and nextInFlight == 0
    all {
      inFlight > 0,
      inFlight' = nextInFlight,
      pending' = pending,
      stopping' = stopping,
      listenerOpen' = listenerOpen,
      drained' = nextDrained,
      socketRemoved' = socketRemoved,
      lastAction' = if (nextDrained) "Drained" else "Continue",
    }
  }

  // `RunnerAcceptState::step(AcceptEvent::StopRequested)`
  action stopRequested: bool = {
    val nextDrained = inFlight == 0
    all {
      not(socketRemoved),
      stopping' = true,
      listenerOpen' = false,
      pending' = 0,
      inFlight' = inFlight,
      drained' = nextDrained,
      socketRemoved' = socketRemoved,
      lastAction' = if (nextDrained) "Drained" else if (listenerOpen) "CloseListener" else "Continue",
    }
  }

  // Shell removes `runner.sock` only after `AcceptLoop::stop_and_join` drains.
  action removeSocket: bool = all {
    drained,
    not(socketRemoved),
    socketRemoved' = true,
    inFlight' = inFlight,
    pending' = pending,
    stopping' = stopping,
    listenerOpen' = listenerOpen,
    drained' = drained,
    lastAction' = "Removed",
  }

  // Terminal stuttering step once runner.sock is removed so tlx does not flag deadlock.
  action done: bool = all {
    socketRemoved,
    socketRemoved' = socketRemoved,
    inFlight' = inFlight,
    pending' = pending,
    stopping' = stopping,
    listenerOpen' = listenerOpen,
    drained' = drained,
    lastAction' = lastAction,
  }

  action step = any {
    nondet count = oneOf(Set(1, 2, 3))
    enqueueBurst(count),
    connectionArrived,
    requestFinished,
    stopRequested,
    removeSocket,
    done,
  }

  val inv_bounded_concurrency = 0 <= inFlight and inFlight <= LIMIT
  val inv_listener_closed_on_stop = stopping implies not(listenerOpen)
  val inv_no_dispatch_while_stopping =
    (lastAction == "Dispatch") implies (not(stopping) and listenerOpen and inFlight > 0)
  val inv_defer_only_when_full_or_stopping =
    (lastAction == "Defer") implies not(canAcceptState(stopping, listenerOpen, inFlight))
  val inv_clean_drain =
    (drained implies (stopping and not(listenerOpen) and inFlight == 0))
    and (socketRemoved implies (drained and not(listenerOpen) and inFlight == 0))

  // r[verify cluster.runner-accept]
  val inv_safety = all {
    inv_bounded_concurrency,
    inv_listener_closed_on_stop,
    inv_no_dispatch_while_stopping,
    inv_defer_only_when_full_or_stopping,
    inv_clean_drain,
  }

  // Trace 1: A burst of LIMIT connections dispatches back-to-back without tick delay.
  run burstAcceptsWithoutTickDelayTest = {
    init
      .then(enqueueBurst(3))
      .then(connectionArrived)
      .then(connectionArrived)
      .then(connectionArrived)
      .expect(inFlight == 3 and pending == 0 and lastAction == "Dispatch" and inv_safety)
  }

  // Trace 2: Excess burst connections defer at LIMIT and dispatch as soon as one finishes.
  run backpressureDefersUntilFinishTest = {
    init
      .then(enqueueBurst(3))
      .then(enqueueBurst(1))
      .then(connectionArrived)
      .then(connectionArrived)
      .then(connectionArrived)
      .then(connectionArrived)
      .expect(inFlight == 3 and pending == 1 and lastAction == "Defer" and inv_safety)
      .then(requestFinished)
      .then(connectionArrived)
      .expect(inFlight == 3 and pending == 0 and lastAction == "Dispatch" and inv_safety)
  }

  // Trace 3: Stop while idle closes the listener, drains immediately, and allows socket removal.
  run stopWhileIdleDrainsImmediatelyTest = {
    init
      .then(stopRequested)
      .expect(stopping and not(listenerOpen) and drained and lastAction == "Drained" and inv_safety)
      .then(removeSocket)
      .expect(socketRemoved and inFlight == 0 and inv_safety)
  }

  // Trace 4: Stop with in-flight work closes the listener and drains only when the last finishes.
  run stopClosesListenerAndDrainsInFlightTest = {
    init
      .then(enqueueBurst(2))
      .then(connectionArrived)
      .then(connectionArrived)
      .then(stopRequested)
      .expect(stopping and not(listenerOpen) and not(drained) and lastAction == "CloseListener" and inv_safety)
      .then(requestFinished)
      .expect(not(drained) and inFlight == 1 and lastAction == "Continue" and inv_safety)
      .then(requestFinished)
      .expect(drained and inFlight == 0 and lastAction == "Drained" and inv_safety)
      .then(removeSocket)
      .expect(socketRemoved and inv_safety)
  }
}
