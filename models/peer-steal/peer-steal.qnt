// Bounded protocol model of multi-site peer work stealing, owner-pushed
// queue_sync, staleness expiry, steal placeholders, per-peer failure caps,
// connectivity loss timeout, and reconnect reconciliation.
//
// Models one owner site, one stealable container job, and two allowlisted
// peer sites (1 and 2). Captures:
//   - Owner-pushed queue_sync snapshots, removal deltas, heartbeats, and
//     staleness expiry when an owner goes silent or a link drops.
//   - Priority-tiered stealing (higher-priority fresh peer entries preempt
//     lower-priority entries; same-tier entries are picked nondeterministically)
//     and local-job-first gating on the stealing host.
//   - Durable steal placeholder lifecycle:
//       none -> reserved -> claimed -> accepted -> fetching -> running
//       -> finished -> none (cleanup), or -> stopping -> released on expiry
//       (holding host CPUs until stop/cleanup is confirmed), or -> released
//       on refusal, claim timeout, or peer restart before acceptance.
//   - Competing claim races (at most one winner; loser refused with "taken"),
//     local start racing a claim (loser refused with "started"), and refusal of
//     offers without a matching live placeholder claim.
//   - Unconfirmed offered and active stolen attempts timing out after lease +
//     grace on connectivity loss, returning to queued, incrementing the failed
//     peer's failure count (capped at MAX_FAILURES = 1), blocking that peer
//     while keeping healthy peers and the owner's own hosts eligible.
//   - Reconnect reconciliation: owner pushes a fresh snapshot; a peer holding a
//     durable pre-expiry finished result pushes complete, which the owner
//     atomically accepts iff the job is still queued (or stolen by that attempt)
//     and rejects once started on an own host, claimed/offered to another peer,
//     or already settled.
//   - Restarts on either site.
module peer_steal {
  val PEERS = Set(1, 2)
  val MAX_EPOCHS = 2
  val MAX_FAILURES = 1
  val LEASE = 2
  val GRACE = 2
  val STALE_TICKS = 2
  val CLAIM_TICKS = 2
  val JOB_CPUS = 2
  val HOST_CPUS = 4

  type Peer = {
    up: bool,
    link: bool,
    viewFresh: bool,
    viewHasJob: bool,
    staleTimer: int,
    localWaiting: bool,
    highPrioPending: bool,
    phStage: str,
    phEpoch: int,
    phCpus: int,
    phReservedFresh: bool,
    phReservedNoLocal: bool,
    phReservedTopPrio: bool,
    claimTimer: int,
    heldGrant: int,
    retainedResultEpoch: int,
    lastReply: str,
  }

  type State = {
    ownerUp: bool,
    jobState: str,
    epoch: int,
    activePeer: int,
    activeGrant: int,
    settledBy: int,
    settledFromState: str,
    settlementCount: int,
    failures: int -> int,
    timedOutAttempt: int -> int,
    peers: int -> Peer,
  }

  var st: State

  pure val emptyPeer: Peer = {
    up: true,
    link: true,
    viewFresh: false,
    viewHasJob: false,
    staleTimer: 0,
    localWaiting: false,
    highPrioPending: false,
    phStage: "none",
    phEpoch: 0,
    phCpus: 0,
    phReservedFresh: false,
    phReservedNoLocal: false,
    phReservedTopPrio: false,
    claimTimer: 0,
    heldGrant: 0,
    retainedResultEpoch: 0,
    lastReply: "none",
  }

  pure def initialState: State = {
    ownerUp: true,
    jobState: "queued",
    epoch: 0,
    activePeer: 0,
    activeGrant: 0,
    settledBy: 0,
    settledFromState: "none",
    settlementCount: 0,
    failures: PEERS.mapBy(_ => 0),
    timedOutAttempt: PEERS.mapBy(_ => 0),
    peers: PEERS.mapBy(_ => emptyPeer),
  }

  action init = {
    st' = initialState
  }

  pure def peerRow(s: State, p: int): Peer = s.peers.get(p)
  pure def withPeer(s: State, p: int, r: Peer): State =
    s.with("peers", s.peers.set(p, r))
  pure def dec(n: int, floor: int): int = if (n > floor) n - 1 else floor
  pure def peerEligible(s: State, p: int): bool =
    s.failures.get(p) < MAX_FAILURES
  pure def isLivePlaceholder(stage: str): bool =
    stage == "reserved" or stage == "claimed" or stage == "accepted" or
    stage == "fetching" or stage == "running" or stage == "stopping" or
    stage == "finished"
  pure def isExecuting(stage: str): bool =
    stage == "accepted" or stage == "fetching" or stage == "running"

  // --- Owner-pushed queue_sync and staleness ---

  // Owner proactively pushes a fresh filtered snapshot on connect/reconnect.
  action pushSnapshot(p: int): bool = {
    val r = peerRow(st, p)
    val visible = st.jobState == "queued" and peerEligible(st, p)
    all {
      st.ownerUp,
      r.up,
      r.link,
      not(r.viewFresh) or (r.viewHasJob != visible),
      st' = withPeer(st, p, {
        ...r,
        viewFresh: true,
        viewHasJob: visible,
        staleTimer: STALE_TICKS,
      }),
    }
  }

  // Owner pushes a freshness heartbeat while connected.
  action pushHeartbeat(p: int): bool = {
    val r = peerRow(st, p)
    all {
      st.ownerUp,
      r.up,
      r.link,
      r.viewFresh,
      r.staleTimer < STALE_TICKS,
      st' = withPeer(st, p, { ...r, staleTimer: STALE_TICKS }),
    }
  }

  // Receiver detects a sequence gap and marks the cached view stale.
  action detectSeqGap(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      r.viewFresh,
      st' = withPeer(st, p, { ...r, viewFresh: false, staleTimer: 0 }),
    }
  }

  // --- Local-job-first and priority-tier environment toggles ---

  action toggleLocalWaiting(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      st' = withPeer(st, p, { ...r, localWaiting: not(r.localWaiting) }),
    }
  }

  action toggleHighPrio(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      st' = withPeer(st, p, { ...r, highPrioPending: not(r.highPrioPending) }),
    }
  }

  // --- Steal placeholder reservation and claim ---

  // Peer reserves CPUs locally before sending claim, only from a fresh view,
  // with no waiting local job and no higher-priority fresh peer entry.
  action reservePlaceholder(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      r.link,
      r.viewFresh,
      r.viewHasJob,
      not(r.localWaiting),
      not(r.highPrioPending),
      r.phStage == "none" or r.phStage == "released",
      r.retainedResultEpoch == 0,
      st' = withPeer(st, p, {
        ...r,
        phStage: "reserved",
        phEpoch: 0,
        phCpus: JOB_CPUS,
        phReservedFresh: r.viewFresh,
        phReservedNoLocal: not(r.localWaiting),
        phReservedTopPrio: not(r.highPrioPending),
        claimTimer: CLAIM_TICKS,
      }),
    }
  }

  // Peer sends claim after reserving a placeholder.
  action sendClaim(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      r.link,
      r.phStage == "reserved",
      st' = withPeer(st, p, { ...r, phStage: "claimed" }),
    }
  }

  // Owner grants at most one claim for the queued job, transitions queued ->
  // offered, and journals the initial grant.
  action grantClaim(p: int): bool = {
    val r = peerRow(st, p)
    all {
      st.ownerUp,
      r.up,
      r.link,
      st.jobState == "queued",
      st.epoch < MAX_EPOCHS,
      peerEligible(st, p),
      r.phStage == "claimed",
      r.phEpoch == 0,
      val nextEpoch = st.epoch + 1
      st' = withPeer({
        ...st,
        jobState: "offered",
        epoch: nextEpoch,
        activePeer: p,
        activeGrant: LEASE,
      }, p, { ...r, phEpoch: nextEpoch }),
    }
  }

  // Owner refuses a competing or ineligible claim (taken, started, expired,
  // or policy/failure cap); peer releases its placeholder.
  action refuseClaim(p: int): bool = {
    val r = peerRow(st, p)
    val ineligible = st.jobState != "queued" or not(peerEligible(st, p)) or st.epoch >= MAX_EPOCHS
    all {
      st.ownerUp,
      r.up,
      r.link,
      r.phStage == "claimed",
      r.phEpoch == 0,
      ineligible,
      st' = withPeer(st, p, {
        ...r,
        phStage: "released",
        phEpoch: 0,
        phCpus: 0,
        phReservedFresh: false,
        phReservedNoLocal: false,
        phReservedTopPrio: false,
        claimTimer: 0,
      }),
    }
  }

  // --- Offer acceptance, execution, and renewal ---

  // Peer accepts Offer matching its live claimed placeholder; owner marks
  // job stolen (working) once acceptance arrives before deadline - drift.
  action acceptOffer(p: int): bool = {
    val r = peerRow(st, p)
    all {
      st.ownerUp,
      r.up,
      r.link,
      st.jobState == "offered",
      st.activePeer == p,
      st.activeGrant > 0,
      r.phStage == "claimed",
      r.phEpoch == st.epoch,
      st' = withPeer({
        ...st,
        jobState: "stolen",
      }, p, {
        ...r,
        phStage: "accepted",
        heldGrant: st.activeGrant,
        claimTimer: 0,
      }),
    }
  }

  // Peer fetches and verifies the self-sufficient job archive.
  action fetchArchive(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      r.link,
      r.phStage == "accepted",
      r.heldGrant > 0,
      st' = withPeer(st, p, { ...r, phStage: "fetching" }),
    }
  }

  // Peer starts execution after verifying archive hash.
  action startRemote(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      r.phStage == "fetching",
      r.heldGrant > 0,
      st' = withPeer(st, p, { ...r, phStage: "running" }),
    }
  }

  // Owner renews a live stolen lease while connected.
  action renewLease(p: int): bool = {
    val r = peerRow(st, p)
    all {
      st.ownerUp,
      r.up,
      r.link,
      st.jobState == "stolen",
      st.activePeer == p,
      st.activeGrant > 0,
      st.activeGrant < LEASE,
      isExecuting(r.phStage),
      r.phEpoch == st.epoch,
      r.heldGrant > 0,
      st' = withPeer({
        ...st,
        activeGrant: LEASE,
      }, p, { ...r, heldGrant: LEASE }),
    }
  }

  // Peer finishes execution before lease expiry and durably retains full results.
  action finishRemote(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      r.phStage == "running",
      r.heldGrant > 0,
      st' = withPeer(st, p, {
        ...r,
        phStage: "finished",
        retainedResultEpoch: r.phEpoch,
      }),
    }
  }

  // Peer cleans up container after normal finish and frees placeholder host
  // CPUs while durably keeping retainedResultEpoch until accepted or rejected.
  action cleanupPlaceholder(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      r.phStage == "finished",
      st' = withPeer(st, p, {
        ...r,
        phStage: "none",
        phEpoch: 0,
        phCpus: 0,
        phReservedFresh: false,
        phReservedNoLocal: false,
        phReservedTopPrio: false,
        heldGrant: 0,
      }),
    }
  }

  // Peer confirms container stop and cleanup after lease expiry, releasing the
  // placeholder reservation only once stop is confirmed.
  action confirmStopCleanup(p: int): bool = {
    val r = peerRow(st, p)
    all {
      r.up,
      r.phStage == "stopping",
      st' = withPeer(st, p, {
        ...r,
        phStage: "released",
        phEpoch: 0,
        phCpus: 0,
        phReservedFresh: false,
        phReservedNoLocal: false,
        phReservedTopPrio: false,
        heldGrant: 0,
      }),
    }
  }

  // --- Reconnect reconciliation & complete push (result holder initiates) ---

  // Peer pushes complete for its durably retained pre-expiry result.
  // Owner atomically accepts iff job is still stolen by this attempt OR
  // returned to queued with this attempt retained; rejects otherwise.
  action pushComplete(p: int): bool = {
    val r = peerRow(st, p)
    val resEpoch = r.retainedResultEpoch
    val canAcceptStolen =
      st.jobState == "stolen" and st.activePeer == p and st.epoch == resEpoch
    val canAcceptQueued =
      st.jobState == "queued" and st.timedOutAttempt.get(p) == resEpoch
    val accepted = canAcceptStolen or canAcceptQueued
    all {
      st.ownerUp,
      r.up,
      r.link,
      resEpoch > 0,
      if (accepted) {
        st' = withPeer({
          ...st,
          jobState: "finished",
          activePeer: 0,
          activeGrant: 0,
          settledBy: p,
          settledFromState: st.jobState,
          settlementCount: st.settlementCount + 1,
        }, p, {
          ...r,
          retainedResultEpoch: 0,
          lastReply: "accepted",
        })
      } else {
        st' = withPeer(st, p, {
          ...r,
          retainedResultEpoch: 0,
          lastReply: "rejected",
        })
      },
    }
  }

  // --- Owner local start and local completion ---

  // Local host frees up and starts the queued job, pushing removal delta to
  // connected peers.
  action startLocal: bool = {
    all {
      st.ownerUp,
      st.jobState == "queued",
      st' = {
        ...st,
        jobState: "running_own",
        peers: PEERS.mapBy(p => {
          val r = peerRow(st, p)
          if (r.up and r.link and r.viewFresh) { ...r, viewHasJob: false }
          else r
        }),
      },
    }
  }

  action finishLocal: bool = {
    all {
      st.ownerUp,
      st.jobState == "running_own",
      st' = {
        ...st,
        jobState: "finished",
        settledBy: 3,
        settledFromState: st.jobState,
        settlementCount: st.settlementCount + 1,
      },
    }
  }

  // --- Timeout on connectivity loss, per-peer failure cap ---

  // After grant deadline + grace elapses with no terminal result, owner
  // returns offered or stolen job to queued, increments that peer's failure
  // count, and retains the timed-out attempt id for late-result matching.
  action timeoutAttempt: bool = {
    val p = st.activePeer
    all {
      st.ownerUp,
      st.jobState == "offered" or st.jobState == "stolen",
      p > 0,
      st.activeGrant <= -GRACE,
      val newFails = st.failures.get(p) + 1
      st' = {
        ...st,
        jobState: "queued",
        activePeer: 0,
        activeGrant: 0,
        failures: st.failures.set(p, newFails),
        timedOutAttempt: st.timedOutAttempt.set(p, st.epoch),
      },
    }
  }

  // --- Time progression, link drops, and restarts ---

  pure def tickPeer(r: Peer): Peer = {
    val nextStale = dec(r.staleTimer, 0)
    val nextFresh = r.viewFresh and nextStale > 0
    val nextClaim =
      if (r.phStage == "reserved" or r.phStage == "claimed") dec(r.claimTimer, 0)
      else 0
    val claimTimedOut =
      (r.phStage == "reserved" or r.phStage == "claimed") and nextClaim == 0
    val nextHeld =
      if (isExecuting(r.phStage)) dec(r.heldGrant, -1) else r.heldGrant
    val leaseExpired = isExecuting(r.phStage) and nextHeld <= 0
    if (claimTimedOut) {
      {
        ...r,
        staleTimer: nextStale,
        viewFresh: nextFresh,
        phStage: "released",
        phEpoch: 0,
        phCpus: 0,
        phReservedFresh: false,
        phReservedNoLocal: false,
        phReservedTopPrio: false,
        claimTimer: 0,
        heldGrant: 0,
      }
    } else if (leaseExpired) {
      // Hold placeholder CPUs in "stopping" until stop/cleanup is confirmed.
      {
        ...r,
        staleTimer: nextStale,
        viewFresh: nextFresh,
        phStage: "stopping",
        heldGrant: 0,
      }
    } else {
      {
        ...r,
        staleTimer: nextStale,
        viewFresh: nextFresh,
        claimTimer: nextClaim,
        heldGrant: nextHeld,
      }
    }
  }

  action tick: bool = {
    val nextGrant =
      if (st.jobState == "offered" or st.jobState == "stolen")
        dec(st.activeGrant, -GRACE)
      else st.activeGrant
    st' = {
      ...st,
      activeGrant: nextGrant,
      peers: PEERS.mapBy(p => tickPeer(peerRow(st, p))),
    }
  }

  // Link drop marks the peer's cached queue view stale immediately.
  action partitionOrHeal(p: int): bool = {
    val r = peerRow(st, p)
    val nextLink = not(r.link)
    st' = withPeer(st, p, {
      ...r,
      link: nextLink,
      viewFresh: if (nextLink) r.viewFresh else false,
      staleTimer: if (nextLink) r.staleTimer else 0,
    })
  }

  // Owner crash/restart preserves journaled jobState, epoch, failures, and
  // timedOutAttempt.
  action crashOrRestartOwner: bool = {
    st' = { ...st, ownerUp: not(st.ownerUp) }
  }

  // Peer crash/restart releases unaccepted placeholders and loses cached
  // queue freshness, while durably retaining finished pre-expiry results.
  action crashOrRestartPeer(p: int): bool = {
    val r = peerRow(st, p)
    val nextUp = not(r.up)
    val dropUnaccepted =
      not(nextUp) and (r.phStage == "reserved" or r.phStage == "claimed")
    st' = withPeer(st, p, {
      ...r,
      up: nextUp,
      viewFresh: if (nextUp) r.viewFresh else false,
      staleTimer: if (nextUp) r.staleTimer else 0,
      phStage: if (dropUnaccepted) "released" else r.phStage,
      phEpoch: if (dropUnaccepted) 0 else r.phEpoch,
      phCpus: if (dropUnaccepted) 0 else r.phCpus,
      phReservedFresh: if (dropUnaccepted) false else r.phReservedFresh,
      phReservedNoLocal: if (dropUnaccepted) false else r.phReservedNoLocal,
      phReservedTopPrio: if (dropUnaccepted) false else r.phReservedTopPrio,
      claimTimer: if (dropUnaccepted) 0 else r.claimTimer,
    })
  }

  action step = any {
    tick,
    startLocal,
    finishLocal,
    timeoutAttempt,
    crashOrRestartOwner,
    nondet p = PEERS.oneOf()
    any {
      pushSnapshot(p),
      pushHeartbeat(p),
      detectSeqGap(p),
      toggleLocalWaiting(p),
      toggleHighPrio(p),
      reservePlaceholder(p),
      sendClaim(p),
      grantClaim(p),
      refuseClaim(p),
      acceptOffer(p),
      fetchArchive(p),
      startRemote(p),
      renewLease(p),
      finishRemote(p),
      cleanupPlaceholder(p),
      confirmStopCleanup(p),
      pushComplete(p),
      partitionOrHeal(p),
      crashOrRestartPeer(p),
    },
  }

  // --- Safety invariants ---

  val inv_one_outcome: bool =
    st.settlementCount <= 1 and
    (st.jobState == "finished" implies (st.settledBy != 0 and st.settlementCount == 1)) and
    (st.jobState != "finished" implies (st.settledBy == 0 and st.settlementCount == 0))

  val inv_stale_view_excluded: bool =
    PEERS.forall(p => {
      val r = peerRow(st, p)
      (not(r.link) implies not(r.viewFresh)) and
      (isLivePlaceholder(r.phStage) implies r.phReservedFresh)
    })

  val inv_per_peer_failure_cap: bool =
    PEERS.forall(p =>
      (st.failures.get(p) >= MAX_FAILURES) implies
        not((st.jobState == "offered" or st.jobState == "stolen") and st.activePeer == p)
    )

  val inv_local_job_priority: bool =
    PEERS.forall(p => {
      val r = peerRow(st, p)
      isLivePlaceholder(r.phStage) implies (r.phReservedNoLocal and r.phReservedTopPrio)
    })

  val inv_late_result_accept_reject: bool =
    (st.settledBy == 0 implies st.settledFromState == "none") and
    (st.settledBy == 3 implies st.settledFromState == "running_own") and
    (st.settledBy.in(PEERS) implies
      (st.settledFromState == "stolen" or st.settledFromState == "queued"))

  val inv_single_claim_and_offer: bool =
    ((st.jobState == "offered" or st.jobState == "stolen") implies
      (st.activePeer.in(PEERS) and st.epoch > 0)) and
    ((st.jobState == "queued" or st.jobState == "running_own" or st.jobState == "finished") implies
      st.activePeer == 0) and
    PEERS.forall(p => {
      val r = peerRow(st, p)
      isExecuting(r.phStage) implies
        (r.phEpoch > 0 and
          ((st.activePeer == p and st.epoch == r.phEpoch) or
           st.timedOutAttempt.get(p) == r.phEpoch))
    })

  val inv_placeholder_capacity: bool =
    PEERS.forall(p => {
      val r = peerRow(st, p)
      (isLivePlaceholder(r.phStage) implies (r.phCpus == JOB_CPUS and r.phCpus <= HOST_CPUS)) and
      (not(isLivePlaceholder(r.phStage)) implies r.phCpus == 0)
    })

  // r[verify cluster.peer-steal]
  val inv_safety: bool =
    inv_one_outcome and
    inv_stale_view_excluded and
    inv_per_peer_failure_cap and
    inv_local_job_priority and
    inv_late_result_accept_reject and
    inv_single_claim_and_offer and
    inv_placeholder_capacity

  // --- Directed traces (quint test) ---

  // 1. Happy path: snapshot -> reserve -> claim -> offer -> accept -> fetch ->
  //    run -> finish -> cleanup -> pushComplete -> accepted.
  run happyStealTest =
    init
      .then(pushSnapshot(1))
      .then(reservePlaceholder(1))
      .then(sendClaim(1))
      .then(grantClaim(1))
      .then(acceptOffer(1))
      .then(fetchArchive(1))
      .then(startRemote(1))
      .then(finishRemote(1))
      .then(cleanupPlaceholder(1))
      .then(pushComplete(1))
      .then(all {
        assert(st.jobState == "finished"),
        assert(st.settledBy == 1),
        assert(st.settledFromState == "stolen"),
        assert(peerRow(st, 1).phCpus == 0),
        assert(peerRow(st, 1).lastReply == "accepted"),
        assert(inv_safety),
        st' = st,
      })

  // 2. Competing claim race: both peers reserve & claim; peer 1 wins, peer 2
  //    is refused ("taken") and releases its placeholder.
  run claimRaceTest =
    init
      .then(pushSnapshot(1))
      .then(pushSnapshot(2))
      .then(reservePlaceholder(1))
      .then(reservePlaceholder(2))
      .then(sendClaim(1))
      .then(sendClaim(2))
      .then(grantClaim(1))
      .then(refuseClaim(2))
      .then(all {
        assert(st.jobState == "offered"),
        assert(st.activePeer == 1),
        assert(peerRow(st, 2).phStage == "released"),
        assert(peerRow(st, 2).phCpus == 0),
        assert(inv_safety),
        st' = st,
      })

  // 3. Silent owner staleness expiry: view goes stale after STALE_TICKS ticks,
  //    blocking reservePlaceholder until reconnect pushSnapshot restores it.
  run staleViewBlocksStealTest =
    init
      .then(pushSnapshot(1))
      .then(tick)
      .then(tick)
      .then(all {
        assert(not(peerRow(st, 1).viewFresh)),
        st' = st,
      })
      .then(pushSnapshot(1))
      .then(reservePlaceholder(1))
      .then(all {
        assert(peerRow(st, 1).phStage == "reserved"),
        assert(inv_safety),
        st' = st,
      })

  // 4. Local start races a claim: owner starts locally, pushes removal delta,
  //    refuses racing claim ("started"), and settles locally.
  run localStartRacesClaimTest =
    init
      .then(pushSnapshot(1))
      .then(reservePlaceholder(1))
      .then(sendClaim(1))
      .then(startLocal)
      .then(refuseClaim(1))
      .then(finishLocal)
      .then(all {
        assert(st.jobState == "finished"),
        assert(st.settledBy == 3),
        assert(st.settledFromState == "running_own"),
        assert(peerRow(st, 1).phStage == "released"),
        assert(not(peerRow(st, 1).viewHasJob)),
        assert(inv_safety),
        st' = st,
      })

  // 5. Connectivity loss during stolen execution -> timeout -> peer 1 blocked
  //    by MAX_FAILURES = 1 -> peer 1 finishes pre-expiry and reconnects while
  //    still queued -> owner accepts late result!
  run reconnectAcceptsWhenQueuedTest =
    init
      .then(pushSnapshot(1))
      .then(reservePlaceholder(1))
      .then(sendClaim(1))
      .then(grantClaim(1))
      .then(acceptOffer(1))
      .then(fetchArchive(1))
      .then(startRemote(1))
      .then(partitionOrHeal(1))
      .then(finishRemote(1))
      .then(cleanupPlaceholder(1))
      .then(tick)
      .then(tick)
      .then(tick)
      .then(tick)
      .then(timeoutAttempt)
      .then(all {
        assert(st.jobState == "queued"),
        assert(st.failures.get(1) == 1),
        assert(st.timedOutAttempt.get(1) == 1),
        st' = st,
      })
      .then(partitionOrHeal(1))
      .then(pushComplete(1))
      .then(all {
        assert(st.jobState == "finished"),
        assert(st.settledBy == 1),
        assert(st.settledFromState == "queued"),
        assert(peerRow(st, 1).lastReply == "accepted"),
        assert(inv_safety),
        st' = st,
      })

  // 6. Connectivity loss -> timeout -> peer 1 blocked -> healthy peer 2 steals
  //    and settles -> peer 1 reconnects with late result -> rejected!
  run healthyPeerRestealAndLateRejectTest =
    init
      .then(pushSnapshot(1))
      .then(pushSnapshot(2))
      .then(reservePlaceholder(1))
      .then(sendClaim(1))
      .then(grantClaim(1))
      .then(acceptOffer(1))
      .then(fetchArchive(1))
      .then(startRemote(1))
      .then(partitionOrHeal(1))
      .then(finishRemote(1))
      .then(cleanupPlaceholder(1))
      .then(tick)
      .then(tick)
      .then(tick)
      .then(tick)
      .then(timeoutAttempt)
      .then(pushSnapshot(2))
      .then(reservePlaceholder(2))
      .then(sendClaim(2))
      .then(grantClaim(2))
      .then(acceptOffer(2))
      .then(fetchArchive(2))
      .then(startRemote(2))
      .then(finishRemote(2))
      .then(cleanupPlaceholder(2))
      .then(pushComplete(2))
      .then(partitionOrHeal(1))
      .then(pushComplete(1))
      .then(all {
        assert(st.jobState == "finished"),
        assert(st.settledBy == 2),
        assert(st.settlementCount == 1),
        assert(peerRow(st, 1).lastReply == "rejected"),
        assert(peerRow(st, 2).lastReply == "accepted"),
        assert(inv_safety),
        st' = st,
      })

  // 7. Reconnect late result rejected when owner already started locally.
  run lateResultRejectedAfterLocalStartTest =
    init
      .then(pushSnapshot(1))
      .then(reservePlaceholder(1))
      .then(sendClaim(1))
      .then(grantClaim(1))
      .then(acceptOffer(1))
      .then(fetchArchive(1))
      .then(startRemote(1))
      .then(partitionOrHeal(1))
      .then(finishRemote(1))
      .then(cleanupPlaceholder(1))
      .then(tick)
      .then(tick)
      .then(tick)
      .then(tick)
      .then(timeoutAttempt)
      .then(startLocal)
      .then(partitionOrHeal(1))
      .then(pushComplete(1))
      .then(finishLocal)
      .then(all {
        assert(st.jobState == "finished"),
        assert(st.settledBy == 3),
        assert(st.settlementCount == 1),
        assert(peerRow(st, 1).lastReply == "rejected"),
        assert(inv_safety),
        st' = st,
      })

  // 8. Claim timeout and restart release unaccepted placeholders cleanly.
  run claimTimeoutAndRestartTest =
    init
      .then(pushSnapshot(1))
      .then(reservePlaceholder(1))
      .then(sendClaim(1))
      .then(tick)
      .then(tick)
      .then(all {
        assert(peerRow(st, 1).phStage == "released"),
        assert(peerRow(st, 1).phCpus == 0),
        assert(inv_safety),
        st' = st,
      })
      .then(pushSnapshot(1))
      .then(reservePlaceholder(1))
      .then(crashOrRestartPeer(1))
      .then(crashOrRestartPeer(1))
      .then(all {
        assert(peerRow(st, 1).phStage == "released"),
        assert(peerRow(st, 1).phCpus == 0),
        assert(inv_safety),
        st' = st,
      })

  // 9. Lease expiry during running holds CPUs in "stopping" until stop/cleanup
  //    is confirmed, then releases the placeholder reservation.
  run expiredLeaseHoldsCpusUntilStopConfirmedTest =
    init
      .then(pushSnapshot(1))
      .then(reservePlaceholder(1))
      .then(sendClaim(1))
      .then(grantClaim(1))
      .then(acceptOffer(1))
      .then(fetchArchive(1))
      .then(startRemote(1))
      .then(tick)
      .then(tick)
      .then(all {
        assert(peerRow(st, 1).phStage == "stopping"),
        assert(peerRow(st, 1).phCpus == JOB_CPUS),
        assert(inv_safety),
        st' = st,
      })
      .then(confirmStopCleanup(1))
      .then(all {
        assert(peerRow(st, 1).phStage == "released"),
        assert(peerRow(st, 1).phCpus == 0),
        assert(inv_safety),
        st' = st,
      })
}
