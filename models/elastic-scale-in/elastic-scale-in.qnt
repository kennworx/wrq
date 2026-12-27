// Bounded protocol model of elastic host scale-in: placement racing drain,
// drain cancellation on returning demand, removable transition guarded by
// zero active attempts, zero unsettled placements, and zero pinned checkpoints,
// and spot preemption / boot timeout handling.
//
// Claimed properties (inv_safety):
// - inv_no_placement_while_draining: placements occur only while hostState == "serving".
// - inv_removable_only_when_empty: hostState == "removable" only when activeAttempts,
//   unsettledPlacements, and pinnedCheckpoints are all zero.
// - inv_delete_only_from_removable_or_lost: confirmDelete transitions only from "removable" or "lost".
// - inv_deleted_is_empty: hostState == "deleted" always has zero work.
//
// Bounds:
// - Single elastic host, MAX_ATTEMPTS = 2, MAX_QUEUED = 2.
//
// Rust modules and transitions represented:
// - crates/wrq-core/src/cluster/pool.rs (Pool::draining, select, host_has_active_work)
// - crates/wrq-coordinator/src/cluster/enrollment.rs (ElasticHostPhase, EnrolledHosts)
// - crates/wrq-coordinator/src/cluster/pool_service.rs (start_drain_host, cancel_drain_host,
//   try_mark_host_removable, mark_host_lost, depart_enrolled_host)
//
// Deliberate omissions:
// - Pre-enrollment cloud provisioning phases ("requested", "booting", "enrolled") are modeled here
//   for scale-out/boot-timeout completeness; Rust ElasticHostPhase starts at Serving on enrollment.
// - Multi-host load balancing and provider API retries are omitted; safety invariants are per-host.
module elastic_scale_in {
  val MAX_ATTEMPTS = 2
  val MAX_QUEUED = 2

  type State = {
    hostState: str,
    queuedJobs: int,
    activeAttempts: int,
    unsettledPlacements: int,
    pinnedCheckpoints: int,
    hostStateAtLastPlacement: str,
    workAtRemoval: int,
    deletedFromState: str,
  }

  var st: State

  pure val initialState: State = {
    hostState: "requested",
    queuedJobs: 1,
    activeAttempts: 0,
    unsettledPlacements: 0,
    pinnedCheckpoints: 0,
    hostStateAtLastPlacement: "none",
    workAtRemoval: 0,
    deletedFromState: "none",
  }

  action init = {
    st' = initialState
  }

  pure def totalWork(s: State): int =
    s.activeAttempts + s.unsettledPlacements + s.pinnedCheckpoints

  // --- Lifecycle: requested -> booting -> enrolled -> serving ---

  action providerCreate: bool = all {
    st.hostState == "requested",
    st' = { ...st, hostState: "booting" },
  }

  action enroll: bool = all {
    st.hostState == "booting",
    st' = { ...st, hostState: "enrolled" },
  }

  action bootTimeout: bool = all {
    st.hostState == "booting",
    st' = { ...st, hostState: "lost" },
  }

  action runnerReady: bool = all {
    st.hostState == "enrolled",
    st' = { ...st, hostState: "serving" },
  }

  // --- Queue and placement (only when serving; never while draining) ---

  action submitJob: bool = all {
    st.queuedJobs < MAX_QUEUED,
    st' = { ...st, queuedJobs: st.queuedJobs + 1 },
  }

  action placeJob: bool = all {
    st.hostState == "serving",
    st.queuedJobs > 0,
    st.unsettledPlacements == 0,
    st.activeAttempts < MAX_ATTEMPTS,
    st' = {
      ...st,
      queuedJobs: st.queuedJobs - 1,
      unsettledPlacements: 1,
      hostStateAtLastPlacement: st.hostState,
    },
  }

  // An unsettled placement (in flight when drain starts) may settle into a
  // running attempt or be refused.
  action settlePlacement(pinCheckpoint: bool): bool = all {
    st.unsettledPlacements > 0,
    st.hostState == "serving" or st.hostState == "draining",
    val nextPins = if (pinCheckpoint and st.pinnedCheckpoints == 0) 1 else st.pinnedCheckpoints
    st' = {
      ...st,
      unsettledPlacements: st.unsettledPlacements - 1,
      activeAttempts: st.activeAttempts + 1,
      pinnedCheckpoints: nextPins,
    },
  }

  action refusePlacement: bool = all {
    st.unsettledPlacements > 0,
    st.hostState == "serving" or st.hostState == "draining",
    st' = {
      ...st,
      unsettledPlacements: st.unsettledPlacements - 1,
    },
  }

  action finishAttempt: bool = all {
    st.activeAttempts > 0,
    st.hostState == "serving" or st.hostState == "draining",
    st' = { ...st, activeAttempts: st.activeAttempts - 1 },
  }

  action releaseCheckpoint: bool = all {
    st.pinnedCheckpoints > 0,
    st.hostState == "serving" or st.hostState == "draining",
    st' = { ...st, pinnedCheckpoints: st.pinnedCheckpoints - 1 },
  }

  // --- Drain, cancel drain, removable, preemption, and delete ---

  action startDrain: bool = all {
    st.hostState == "serving",
    st' = { ...st, hostState: "draining" },
  }

  action cancelDrain: bool = all {
    st.hostState == "draining",
    st.queuedJobs > 0,
    st' = { ...st, hostState: "serving" },
  }

  action markRemovable: bool = all {
    st.hostState == "draining",
    st.activeAttempts == 0,
    st.unsettledPlacements == 0,
    st.pinnedCheckpoints == 0,
    st' = {
      ...st,
      hostState: "removable",
      workAtRemoval: totalWork(st),
    },
  }

  // Spot preemption or host loss fences running work and transitions to lost.
  action preempt: bool = all {
    st.hostState == "enrolled" or st.hostState == "serving" or st.hostState == "draining" or st.hostState == "removable",
    st' = {
      ...st,
      hostState: "lost",
      activeAttempts: 0,
      unsettledPlacements: 0,
      pinnedCheckpoints: 0,
    },
  }

  action confirmDelete: bool = all {
    st.hostState == "removable" or st.hostState == "lost",
    st' = {
      ...st,
      hostState: "deleted",
      deletedFromState: st.hostState,
    },
  }

  // Terminal state self-loop so tlx still checks for deadlocks in all non-terminal states.
  action terminalIdle: bool = all {
    st.hostState == "deleted",
    st' = st,
  }

  action step = any {
    providerCreate,
    enroll,
    bootTimeout,
    runnerReady,
    submitJob,
    placeJob,
    settlePlacement(false),
    settlePlacement(true),
    refusePlacement,
    finishAttempt,
    releaseCheckpoint,
    startDrain,
    cancelDrain,
    markRemovable,
    preempt,
    confirmDelete,
    terminalIdle,
  }

  // --- Safety invariants ---

  val inv_no_placement_while_draining: bool =
    st.hostStateAtLastPlacement == "none" or st.hostStateAtLastPlacement == "serving"

  val inv_removable_only_when_empty: bool =
    (st.hostState == "removable" implies totalWork(st) == 0) and
    st.workAtRemoval == 0

  val inv_delete_only_from_removable_or_lost: bool =
    st.deletedFromState == "none" or
    st.deletedFromState == "removable" or
    st.deletedFromState == "lost"

  val inv_deleted_is_empty: bool =
    st.hostState == "deleted" implies totalWork(st) == 0

  // r[verify cluster.elastic-scale]
  val inv_safety: bool =
    inv_no_placement_while_draining and
    inv_removable_only_when_empty and
    inv_delete_only_from_removable_or_lost and
    inv_deleted_is_empty

  // --- Directed traces (quint test) ---

  run happyDrainAndDeleteTest =
    init
      .then(providerCreate)
      .then(enroll)
      .then(runnerReady)
      .then(placeJob)
      .then(settlePlacement(false))
      .then(startDrain)
      .then(finishAttempt)
      .then(markRemovable)
      .then(confirmDelete)
      .then(all {
        assert(st.hostState == "deleted"),
        assert(st.deletedFromState == "removable"),
        assert(inv_safety),
        st' = st,
      })

  run placementRacesDrainAndFinishesBeforeRemovableTest =
    init
      .then(providerCreate)
      .then(enroll)
      .then(runnerReady)
      .then(placeJob)
      .then(startDrain)
      .then(settlePlacement(false))
      .then(finishAttempt)
      .then(markRemovable)
      .then(confirmDelete)
      .then(all {
        assert(st.hostState == "deleted"),
        assert(inv_safety),
        st' = st,
      })

  run pinnedCheckpointBlocksRemovableTest =
    init
      .then(providerCreate)
      .then(enroll)
      .then(runnerReady)
      .then(placeJob)
      .then(settlePlacement(true))
      .then(startDrain)
      .then(finishAttempt)
      .then(all {
        assert(st.hostState == "draining"),
        assert(st.pinnedCheckpoints == 1),
        st' = st,
      })
      .then(releaseCheckpoint)
      .then(markRemovable)
      .then(confirmDelete)
      .then(all {
        assert(st.hostState == "deleted"),
        assert(inv_safety),
        st' = st,
      })

  run cancelDrainWhenDemandReturnsTest =
    init
      .then(providerCreate)
      .then(enroll)
      .then(runnerReady)
      .then(startDrain)
      .then(submitJob)
      .then(cancelDrain)
      .then(placeJob)
      .then(settlePlacement(false))
      .then(all {
        assert(st.hostState == "serving"),
        assert(st.activeAttempts == 1),
        assert(inv_safety),
        st' = st,
      })

  run preemptionDuringDrainingTest =
    init
      .then(providerCreate)
      .then(enroll)
      .then(runnerReady)
      .then(placeJob)
      .then(settlePlacement(false))
      .then(startDrain)
      .then(preempt)
      .then(confirmDelete)
      .then(all {
        assert(st.hostState == "deleted"),
        assert(st.deletedFromState == "lost"),
        assert(inv_safety),
        st' = st,
      })

  run bootTimeoutLeadsToLostAndDeletedTest =
    init
      .then(providerCreate)
      .then(bootTimeout)
      .then(confirmDelete)
      .then(all {
        assert(st.hostState == "deleted"),
        assert(st.deletedFromState == "lost"),
        assert(inv_safety),
        st' = st,
      })
}
