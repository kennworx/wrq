// Bounded protocol model of recordless `runner-cancel` teardown and manager
// settlement (`wrq_core::decide_recordless_cancel`,
// `wrq_core::recordless_safe_to_release`, `runner_service.rs`, and
// `wrq_runner::Runner::cleanup_recordless`).
//
// Models a job whose attempt record (`attempts.sqlite` / `state.json`) is lost
// (e.g. volume switch or crash before state save) or corrupted while owned
// containers and non-persistent volumes still exist on the runner.
//
// Deliberate omissions:
// - `runner.resources(&id)` in Rust lists containers only, whereas
//   `cleanup_recordless` removes owned containers, networks, and non-persistent
//   volumes (plus job-made objects) and returns `Ok(false)` if any volume
//   removal is deferred. The model tracks both `ownedContainers` and
//   `ownedVolumes` so `inv_no_premature_release` checks both on settlement.
// - Per-attempt lock queuing is abstracted as `inFlightStart` mutual exclusion.
//
// Checks safety invariants:
//   - Manager never settles (`Ended`) or releases the ledger while owned
//     containers or non-persistent volumes still exist.
//   - Persistent volumes (`wrq.persistent=true`) and foreign containers are
//     never removed.
//   - Corrupt/unreadable records fail closed (never settle or release).
//
// Also includes directed runs showing:
//   - A missing record with surviving containers settles cleanly on
//     `runner-cancel`, including after a transient teardown failure / retry.
//   - A corrupt record fails closed even on repeated `runner-cancel`.
module recordless_cancel {
  type MgrPhase = str     // "Running" | "Stopping" | "Ended"
  type RecordState = str  // "Present" | "Missing" | "Corrupt"

  var mgrPhase: MgrPhase
  var ledgerHeld: bool
  var recordState: RecordState
  var ownedContainers: int
  var ownedVolumes: int
  var persistentVolumes: int
  var foreignContainers: int
  var inFlightStart: bool
  var lastSafeToRelease: bool
  var lastAction: str

  // Pure sans-IO decision corresponding to `wrq_core::decide_recordless_cancel`.
  pure def shouldTeardownRecordless(
    isCancel: bool,
    record: RecordState,
    lockedStart: bool
  ): bool =
    isCancel and record == "Missing" and not(lockedStart)

  // Pure sans-IO proof check corresponding to `wrq_core::recordless_safe_to_release`.
  pure def computeSafeToRelease(
    record: RecordState,
    containersLeft: int,
    volumesLeft: int,
    teardownOk: bool
  ): bool =
    record == "Missing" and teardownOk and containersLeft == 0 and volumesLeft == 0

  action init = all {
    mgrPhase' = "Running",
    ledgerHeld' = true,
    recordState' = "Present",
    ownedContainers' = 2,
    ownedVolumes' = 1,
    persistentVolumes' = 1,
    foreignContainers' = 1,
    inFlightStart' = false,
    lastSafeToRelease' = false,
    lastAction' = "Init",
  }

  // A start operation acquires the per-attempt lock (only while Running).
  action beginStart = all {
    mgrPhase == "Running",
    not(inFlightStart),
    inFlightStart' = true,
    mgrPhase' = mgrPhase,
    ledgerHeld' = ledgerHeld,
    recordState' = recordState,
    ownedContainers' = ownedContainers,
    ownedVolumes' = ownedVolumes,
    persistentVolumes' = persistentVolumes,
    foreignContainers' = foreignContainers,
    lastSafeToRelease' = lastSafeToRelease,
    lastAction' = "BeginStart",
  }

  // The in-flight start releases the per-attempt lock.
  action finishStart = all {
    inFlightStart,
    inFlightStart' = false,
    mgrPhase' = mgrPhase,
    ledgerHeld' = ledgerHeld,
    recordState' = recordState,
    ownedContainers' = ownedContainers,
    ownedVolumes' = ownedVolumes,
    persistentVolumes' = persistentVolumes,
    foreignContainers' = foreignContainers,
    lastSafeToRelease' = lastSafeToRelease,
    lastAction' = "FinishStart",
  }

  // Runner state volume switches or crashes, losing the attempt record while
  // containers/volumes remain on the container engine.
  action loseRecord = all {
    mgrPhase != "Ended",
    recordState == "Present",
    recordState' = "Missing",
    mgrPhase' = mgrPhase,
    ledgerHeld' = ledgerHeld,
    ownedContainers' = ownedContainers,
    ownedVolumes' = ownedVolumes,
    persistentVolumes' = persistentVolumes,
    foreignContainers' = foreignContainers,
    inFlightStart' = inFlightStart,
    lastSafeToRelease' = lastSafeToRelease,
    lastAction' = "LoseRecord",
  }

  // Attempt record on disk becomes unreadable/corrupt.
  action corruptRecord = all {
    mgrPhase != "Ended",
    recordState == "Present",
    recordState' = "Corrupt",
    mgrPhase' = mgrPhase,
    ledgerHeld' = ledgerHeld,
    ownedContainers' = ownedContainers,
    ownedVolumes' = ownedVolumes,
    persistentVolumes' = persistentVolumes,
    foreignContainers' = foreignContainers,
    inFlightStart' = inFlightStart,
    lastSafeToRelease' = lastSafeToRelease,
    lastAction' = "CorruptRecord",
  }

  // Operator cancels the job or manager enters Stopping after lost contact.
  action requestCancel = all {
    mgrPhase == "Running",
    mgrPhase' = "Stopping",
    ledgerHeld' = ledgerHeld,
    recordState' = recordState,
    ownedContainers' = ownedContainers,
    ownedVolumes' = ownedVolumes,
    persistentVolumes' = persistentVolumes,
    foreignContainers' = foreignContainers,
    inFlightStart' = inFlightStart,
    lastSafeToRelease' = lastSafeToRelease,
    lastAction' = "RequestCancel",
  }

  // Read-only `runner-poll`: never tears down resources. Only releases if
  // record is missing and zero owned resources remain.
  action runnerPoll = {
    val safe = computeSafeToRelease(recordState, ownedContainers, ownedVolumes, true)
    all {
      mgrPhase != "Ended",
      not(inFlightStart),
      mgrPhase' = if (safe) "Ended" else mgrPhase,
      ledgerHeld' = if (safe) false else ledgerHeld,
      recordState' = recordState,
      ownedContainers' = ownedContainers,
      ownedVolumes' = ownedVolumes,
      persistentVolumes' = persistentVolumes,
      foreignContainers' = foreignContainers,
      inFlightStart' = inFlightStart,
      lastSafeToRelease' = safe,
      lastAction' = "Poll",
    }
  }

  // Normal `runner-cancel` when the attempt record is present: stops and cleans
  // up owned containers and non-persistent volumes, then settles.
  action runnerCancelPresent(teardownOk: bool): bool = all {
    mgrPhase == "Stopping",
    recordState == "Present",
    not(inFlightStart),
    ownedContainers' = if (teardownOk) 0 else ownedContainers,
    ownedVolumes' = if (teardownOk) 0 else ownedVolumes,
    mgrPhase' = if (teardownOk) "Ended" else "Stopping",
    ledgerHeld' = if (teardownOk) false else ledgerHeld,
    recordState' = recordState,
    persistentVolumes' = persistentVolumes,
    foreignContainers' = foreignContainers,
    inFlightStart' = inFlightStart,
    lastSafeToRelease' = teardownOk,
    lastAction' = if (teardownOk) "CancelPresentSettled" else "CancelPresentRetry",
  }

  // Fixed `runner-cancel` when the attempt record is missing: serialized by the
  // attempt lock (`not(inFlightStart)`), tears down owned containers and
  // non-persistent volumes (never persistent volumes or foreign containers).
  action runnerCancelRecordless(teardownOk: bool, partialContainers: int, partialVolumes: int): bool = {
    val doTeardown = shouldTeardownRecordless(true, recordState, inFlightStart)
    val nextContainers = if (doTeardown and teardownOk) 0 else partialContainers
    val nextVolumes = if (doTeardown and teardownOk) 0 else partialVolumes
    val safe = computeSafeToRelease(recordState, nextContainers, nextVolumes, teardownOk)
    all {
      mgrPhase == "Stopping",
      recordState == "Missing",
      not(inFlightStart),
      partialContainers >= 0,
      partialContainers <= ownedContainers,
      partialVolumes >= 0,
      partialVolumes <= ownedVolumes,
      ownedContainers' = nextContainers,
      ownedVolumes' = nextVolumes,
      mgrPhase' = if (safe) "Ended" else "Stopping",
      ledgerHeld' = if (safe) false else ledgerHeld,
      recordState' = recordState,
      persistentVolumes' = persistentVolumes,
      foreignContainers' = foreignContainers,
      inFlightStart' = inFlightStart,
      lastSafeToRelease' = safe,
      lastAction' = if (safe) "CancelRecordlessSettled" else "CancelRecordlessRetry",
    }
  }

  // `runner-cancel` when the attempt record is corrupt/unreadable: fails closed,
  // never runs recordless teardown, and never releases the ledger.
  action runnerCancelCorrupt = {
    val doTeardown = shouldTeardownRecordless(true, recordState, inFlightStart)
    all {
      mgrPhase == "Stopping",
      recordState == "Corrupt",
      not(inFlightStart),
      not(doTeardown),
      mgrPhase' = "Stopping",
      ledgerHeld' = ledgerHeld,
      recordState' = recordState,
      ownedContainers' = ownedContainers,
      ownedVolumes' = ownedVolumes,
      persistentVolumes' = persistentVolumes,
      foreignContainers' = foreignContainers,
      inFlightStart' = inFlightStart,
      lastSafeToRelease' = false,
      lastAction' = "CancelCorruptRefused",
    }
  }

  // Terminal stuttering step once settled so tlx does not flag deadlock.
  action done = all {
    mgrPhase == "Ended",
    mgrPhase' = mgrPhase,
    ledgerHeld' = ledgerHeld,
    recordState' = recordState,
    ownedContainers' = ownedContainers,
    ownedVolumes' = ownedVolumes,
    persistentVolumes' = persistentVolumes,
    foreignContainers' = foreignContainers,
    inFlightStart' = inFlightStart,
    lastSafeToRelease' = lastSafeToRelease,
    lastAction' = lastAction,
  }

  action step = any {
    beginStart,
    finishStart,
    loseRecord,
    corruptRecord,
    requestCancel,
    runnerPoll,
    runnerCancelPresent(true),
    runnerCancelPresent(false),
    nondet pc = oneOf(Set(0, 1, 2))
    nondet pv = oneOf(Set(0, 1))
    any {
      runnerCancelRecordless(true, 0, 0),
      runnerCancelRecordless(false, pc, pv),
    },
    runnerCancelCorrupt,
    done,
  }

  // ---- Safety invariants ----

  val inv_no_premature_release: bool =
    mgrPhase == "Ended" implies (not(ledgerHeld) and ownedContainers == 0 and ownedVolumes == 0)

  val inv_ledger_matches_phase: bool =
    ledgerHeld == (mgrPhase != "Ended")

  val inv_persistent_volumes_preserved: bool =
    persistentVolumes == 1

  val inv_foreign_containers_preserved: bool =
    foreignContainers == 1

  val inv_corrupt_never_settles: bool =
    recordState == "Corrupt" implies (mgrPhase != "Ended" and ledgerHeld)

  val inv_safety: bool = and {
    inv_no_premature_release,
    inv_ledger_matches_phase,
    inv_persistent_volumes_preserved,
    inv_foreign_containers_preserved,
    inv_corrupt_never_settles,
  }

  // ---- Directed runs ----

  // Record lost while containers run -> poll does not destroy or release ->
  // cancel hits transient failure (partial cleanup, still Stopping) ->
  // retry cancel succeeds -> settles to Ended with persistent & foreign intact.
  run recordlessCancelRetriesAndSettlesTest =
    init
      .then(loseRecord)
      .then(runnerPoll)
      .then(all {
        assert(mgrPhase == "Running"),
        assert(ownedContainers == 2),
        assert(not(lastSafeToRelease)),
        requestCancel,
      })
      .then(runnerCancelRecordless(false, 1, 1))
      .then(all {
        assert(mgrPhase == "Stopping"),
        assert(ledgerHeld),
        assert(ownedContainers == 1),
        assert(not(lastSafeToRelease)),
        runnerCancelRecordless(true, 0, 0),
      })
      .then(all {
        assert(mgrPhase == "Ended"),
        assert(not(ledgerHeld)),
        assert(ownedContainers == 0),
        assert(ownedVolumes == 0),
        assert(persistentVolumes == 1),
        assert(foreignContainers == 1),
        assert(lastSafeToRelease),
        done,
      })

  // Corrupt record never tears down resources and fails closed.
  run corruptRecordFailsClosedTest =
    init
      .then(corruptRecord)
      .then(requestCancel)
      .then(runnerCancelCorrupt)
      .then(all {
        assert(mgrPhase == "Stopping"),
        assert(ledgerHeld),
        assert(ownedContainers == 2),
        assert(ownedVolumes == 1),
        assert(not(lastSafeToRelease)),
        runnerCancelCorrupt,
      })
}
