// one Job, one origin mgr, a local runner and a peer runner. Design for
// (crates/wrq-coordinator's pool_contact and wrq-runner) and, not a
// replay of current Rust. Checks exclusive execution, bounded stop, fresh reports,
// durable recovery and the offer-side accept policy. TLC checks settlement.
//
// Implementation timings: lease 60 s, renew every 15 s, post-expiry take-back
// grace 90 s, maximum runner-to-origin clock error 5 s, detection AND completed
// stop within 5 s of local expiry. Lease exceeds the ~30 s QUIC idle timeout and
// is below the default lost_grace of 600 s. For last issued deadline E, stop is
// guaranteed by E + 5 + 5 s, even if the grant reply was lost. Take-back at
// E + 90 s leaves 80 s beyond that bound; grace exceeds 60 + 5 + 5 s by 20 s.
// Clocks must remain nondecreasing and within the error bound across restart;
// an independent watchdog must enforce expiry even if the runner service dies.
//
// One tick = 5 s. Relative deadlines saturate only after all their guards have
// expired. The attempt cap stands for the Job's finite hard timeout, not a new
// default. Bound retries to one; after peer loss only the local runner may retry.
// As in ruex's lease and view-change models,
// durable attempt identity and deadlines survive restart; a delayed grant does
// not start a new clock window. The origin journals a grant after observing
// durable preparation. Delivery of launch authorization may be delayed or
// omitted, but a renewal cannot launch. The preparation timer abstracts
// bounded preparation and eventual removal; it is not a runtime setting.
// No disk loss, policy changes, archive transfer, or Docker stop mechanism.
module placement_lease {
  val LEASE = 12
  val RENEW = 3
  val GRACE = 18
  val DRIFT = 1
  val CAP = 18
  val PREPARE = 25 // abstract handoff bound, long enough for cold preparation
  val SETTLEMENT = 15 // 75 s: 30 s logs, 30 s cleanup, 15 s to report (including drift)
  val RUNNERS = Set(1, 2)
  val EPOCHS = Set(1, 2)
  val OFFSETS = Set(-1, 0, 1)
  type Runner = { up: bool, link: bool, skew: int, sent: int, prep: int, grant: int,
                  seen: int, held: int, phase: str, settle: int, sealed: bool, removed: bool,
                  failedCheck: bool }
  // The map key is the attempt epoch carried by the authorization.
  type Launch = { runner: int, remaining: int }
  type State = { up: bool, allowPeer: bool, retry: bool, epoch: int, target: int,
                 cap: int, result: str, badReport: bool, runners: int -> Runner,
                 launches: int -> Launch }
  var st: State

  pure val empty = { up: true, link: true, skew: 0, sent: 0, prep: 0, grant: -GRACE,
                     seen: 0, held: 0, phase: "idle", settle: -DRIFT, sealed: false,
                     removed: false, failedCheck: false }
  pure def initial(peer: bool, retry: bool): State = {
    up: true, allowPeer: peer, retry: retry, epoch: 0, target: 0,
    cap: 0, result: "pending", badReport: false, runners: RUNNERS.mapBy(_ => empty),
    launches: EPOCHS.mapBy(_ => { runner: 0, remaining: -GRACE })
  }
  action init = {
    nondet peer = Set(false, true).oneOf()
    nondet retry = Set(false, true).oneOf()
    st' = initial(peer, retry)
  }

  pure def row(s: State, i: int): Runner = s.runners.get(i)
  pure def withRunner(s: State, i: int, r: Runner): State = s.with("runners", s.runners.set(i, r))
  pure def executing(r: Runner): bool = r.phase == "running" or r.phase == "stopping"
  pure def pending(s: State): bool = s.result == "pending"
  pure def allowed(s: State, i: int): bool = i == 1 or s.allowPeer
  pure def dec(n: int, floor: int): int = if (n > floor) n - 1 else floor

  // Reserve the attempt identity without an execution grant.
  pure def canOffer(s: State, i: int): bool =
    s.up and pending(s) and s.target == 0 and allowed(s, i) and
    (i == 1 or row(s, 2).sent == 0)
  action offer(i: int): bool = all {
    canOffer(st, i),
    st' = withRunner({ ...st, epoch: st.epoch + 1, target: i, cap: 0 }, i,
              { ...row(st, i), sent: st.epoch + 1, prep: PREPARE, grant: -GRACE }),
  }
  action prepare(i: int, accept: bool): bool = {
    val r = row(st, i)
    all { r.up, r.link, r.sent > r.seen, r.prep > 0,
          st' = withRunner(st, i, { ...r, seen: r.sent, held: 0,
                             sealed: false, removed: false, settle: -DRIFT, failedCheck: false,
                             phase: if (accept and allowed(st, i)) "prepared" else "refused" }) }
  }
  // The origin can learn about preparation on a later poll, including after restart.
  action authorize(i: int): bool = {
    val r = row(st, i)
    all { st.up, pending(st), st.target == i, r.up, r.link,
          r.phase == "prepared", r.seen == st.epoch, r.prep > 0,
          val messages = st.launches.set(st.epoch, { runner: i, remaining: LEASE })
          st' = withRunner({ ...st, cap: CAP, launches: messages }, i, { ...r, prep: 0, grant: LEASE }) }
  }
  pure def matchesPreparation(s: State, i: int, epoch: int): bool =
    s.launches.get(epoch).runner == i and row(s, i).seen == epoch
  pure def canLaunch(s: State, i: int, epoch: int): bool = {
    val r = row(s, i)
    r.up and r.link and r.phase == "prepared" and matchesPreparation(s, i, epoch) and
      s.launches.get(epoch).remaining > r.skew
  }
  action launch(i: int, epoch: int): bool = {
    val r = row(st, i)
    val deadline = st.launches.get(epoch).remaining
    all { canLaunch(st, i, epoch), st' = withRunner(st, i, { ...r, held: deadline, phase: "running" }) }
  }
  action renew(i: int): bool = {
    val r = row(st, i)
    all { st.up, pending(st), st.target == i, st.cap > 0, r.phase == "running",
          r.grant <= LEASE - RENEW, r.grant > DRIFT,
          st' = withRunner(st, i, r.with("grant", LEASE)) }
  }
  pure def canReceiveRenew(r: Runner): bool =
    r.up and r.link and r.sent == r.seen and r.phase == "running" and
    r.held > r.skew and r.grant > r.held
  action receiveRenew(i: int): bool = {
    val r = row(st, i)
    all { canReceiveRenew(r), st' = withRunner(st, i, r.with("held", r.grant)) }
  }
  action finish(i: int): bool = {
    val r = row(st, i)
    all { r.phase == "running", r.held > r.skew,
          st' = withRunner(st, i, r.with("phase", "stopped")) }
  }
  // A fresh stopped/absent check with restart disabled precedes the durable seal.
  // A failed check has no transition; an independent enforcer cannot grant it.
  action sealStop(i: int): bool = {
    val r = row(st, i)
    all { r.up, r.phase == "stopped", r.held > r.skew,
          st' = withRunner(st, i, { ...r, phase: "settling", sealed: true,
                                   settle: SETTLEMENT + r.skew }) }
  }
  action save(i: int): bool = {
    val r = row(st, i)
    all { r.up, r.phase == "settling", not(r.removed),
          st' = withRunner(st, i, r.with("phase", "saved")) }
  }
  action runnerCleanup(i: int): bool = {
    val r = row(st, i)
    all { r.up, r.phase == "saved",
          st' = withRunner(st, i, { ...r, phase: "cleaned", removed: true }) }
  }
  action report(i: int): bool = {
    val r = row(st, i)
    all {
      st.up, r.link, r.phase.in(Set("cleaned", "refused")),
      val current = pending(st) and st.target == i and r.seen == st.epoch
      val deadline = if (r.sealed) r.settle else r.prep
      val accept = current and not(r.failedCheck) and deadline > DRIFT
      val s = withRunner(st, i, r.with("phase", "settled"))
      val result = if (r.sealed) "finished" else "refused"
      st' = if (accept) { ...s, result: result, badReport: deadline <= r.skew } else s,
    }
  }
  pure def canTakeBack(s: State, i: int): bool =
    s.up and pending(s) and s.target == i and row(s, i).prep == 0 and row(s, i).grant <= -GRACE
  action takeBack(i: int): bool = all {
    canTakeBack(st, i),
    st' = if (st.retry and st.epoch == 1) st.with("target", 0)
          else st.with("result", "failed"),
  }

  // Enter stopping at local expiry, complete on the next tick at the latest.
  // Running and stopping both count as execution, even with the service down.
  pure def tickRunner(r: Runner, skew: int): Runner = {
    val held = dec(r.held, -DRIFT - 2)
    val settle = dec(r.settle, -DRIFT)
    val prep = dec(r.prep, 0)
    val grant = dec(r.grant, -GRACE)
    val remove = r.phase == "stopping" or (r.phase == "stopped" and held <= skew) or
                 (r.phase.in(Set("settling", "saved")) and settle <= skew) or
                 (r.phase == "prepared" and prep == 0 and grant <= skew)
    val phase = if (remove and r.phase != "saved") "expired"
                else if (r.phase == "running" and held <= skew) "stopping" else r.phase
    { ...r, held: held, settle: settle, skew: skew, phase: phase,
      removed: r.removed or remove, prep: prep, grant: grant }
  }
  action tickWith(a: int, b: int): bool = all {
      a >= row(st, 1).skew - 1, b >= row(st, 2).skew - 1,
      val messages = EPOCHS.mapBy(e => {
        val m = st.launches.get(e)
        m.with("remaining", dec(m.remaining, -GRACE))
      })
      st' = { ...st, cap: dec(st.cap, 0), launches: messages,
              runners: Map(1 -> tickRunner(row(st, 1), a), 2 -> tickRunner(row(st, 2), b)) },
  }
  action tick = {
    nondet a = OFFSETS.oneOf()
    nondet b = OFFSETS.oneOf()
    tickWith(a, b)
  }
  action expire(i: int): bool = all {
    row(st, i).phase == "stopping",
    st' = withRunner(st, i, { ...row(st, i), phase: "expired", removed: true }),
  }
  action failVerification(i: int): bool = {
    val r = row(st, i)
    all { r.sealed, not(r.removed), not(r.failedCheck), r.settle > r.skew,
          st' = withRunner(st, i, r.with("failedCheck", true)) }
  }
  pure def canRevoke(r: Runner): bool = r.sealed and r.failedCheck and not(r.removed)
  action revokeSettlement(i: int): bool = {
    val r = row(st, i)
    all { canRevoke(r), st' = withRunner(st, i, { ...r, removed: true,
                                               phase: if (r.phase == "settling") "expired" else r.phase }) }
  }
  action crashOrRestartOrigin = st' = st.with("up", not(st.up))
  action crashOrRestartRunner(i: int): bool = {
    val r = row(st, i)
    st' = withRunner(st, i, r.with("up", not(r.up)))
  }
  action partitionOrHeal(i: int): bool = {
    val r = row(st, i)
    st' = withRunner(st, i, r.with("link", not(r.link)))
  }
  action step = {
    nondet i = RUNNERS.oneOf()
    nondet epoch = EPOCHS.oneOf()
    any { offer(i), prepare(i, true), prepare(i, false), authorize(i), launch(i, epoch), renew(i),
          receiveRenew(i), finish(i), sealStop(i), save(i), runnerCleanup(i),
          report(i), takeBack(i), tick, expire(i), failVerification(i), revokeSettlement(i),
          crashOrRestartOrigin, crashOrRestartRunner(i), partitionOrHeal(i) }
  }

  val inv_exclusive = RUNNERS.filter(i => executing(row(st, i))).size() <= 1
  val inv_no_execution_after_take_back = RUNNERS.forall(i => {
    val r = row(st, i)
    executing(r) implies (pending(st) and st.target == i and st.epoch == r.seen)
  })
  val inv_expire = RUNNERS.forall(i => {
    val r = row(st, i)
    (r.phase == "running" implies r.held > r.skew) and
      (executing(r) implies r.held > -DRIFT - 1)
  })
  val inv_fresh_report = not(st.badReport)
  val inv_retention = RUNNERS.forall(i => {
    val r = row(st, i)
    r.sealed implies (not(executing(r)) and
      (r.removed and r.settle > r.skew implies r.failedCheck or r.phase.in(Set("cleaned", "settled"))))
  })
  val inv_recoverable = st.epoch.in(0.to(2)) and
    (st.target == 0 implies (pending(st) and st.epoch <= 1)) and
    (st.target != 0 implies row(st, st.target).sent == st.epoch) and
    st.epoch == RUNNERS.fold(0, (n, i) => if (row(st, i).sent > n) row(st, i).sent else n)
  val inv_policy = RUNNERS.forall(i => row(st, i).sent > 0 implies allowed(st, i))
  val inv_local_retry_after_peer = row(st, 2).sent == 2 implies row(st, 1).sent == 1
  val inv_preparation = RUNNERS.forall(i => {
    val r = row(st, i)
    (r.phase == "prepared" implies (not(r.removed) and (r.prep > 0 or r.grant > r.skew))) and
    (executing(r) implies (r.prep == 0 and r.grant >= r.held))
  })
  // r[verify cluster.placement-lease]
  val inv_safety = inv_exclusive and inv_no_execution_after_take_back and inv_expire and
                   inv_fresh_report and inv_retention and inv_recoverable and inv_policy and
                   inv_local_retry_after_peer and inv_preparation

  // Native table projection: one peer attempt with the local runner idle.
  val resultsBound = not(st.retry) and row(st, 1).sent == 0 and row(st, 1).up and row(st, 1).link
                     and RUNNERS.forall(i => row(st, i).skew == 0)

  // Fixed traces reach cases too far from init for the short gate simulation.
  run lostRenewalAndRestartTest = (st' = initial(true, true))
    .then(offer(2)).then(prepare(2, true)).then(authorize(2)).then(launch(2, 1))
    .then(RENEW.reps(_ => tickWith(0, -1))).then(renew(2))
    .then(partitionOrHeal(2)).then(crashOrRestartRunner(2)).then(crashOrRestartOrigin)
    .then((LEASE - RENEW + 1).reps(_ => tickWith(0, -1)))
    .then(all { assert(row(st, 2).phase == "stopping" and inv_safety), tickWith(0, -1) })
    .then(all { assert(row(st, 2).phase == "expired" and inv_safety), crashOrRestartRunner(2) })
    .then(crashOrRestartOrigin)
    .then((GRACE - 2).reps(_ => tickWith(0, -1)))
    // The old held deadline plus grace is not enough; the renewal was issued.
    .then(all { assert(not(canTakeBack(st, 2))), (RENEW - 1).reps(_ => tickWith(0, -1)) })
    .then(all { assert(not(canTakeBack(st, 2))), tickWith(0, -1) })
    .then(takeBack(2)).then(all { assert(not(canOffer(st, 2))), offer(1) })
    .then(prepare(1, true)).then(authorize(1)).then(launch(1, 2))
    .then(all { assert(st.epoch == 2 and inv_safety), st' = st })

  run coldPreparationAndLostRepliesTest = (st' = initial(true, false))
    .then(offer(2)).then((LEASE + 1).reps(_ => tickWith(0, 0)))
    .then(prepare(2, true)).then(partitionOrHeal(2))
    .then(crashOrRestartOrigin).then(crashOrRestartRunner(2))
    .then(crashOrRestartOrigin).then(crashOrRestartRunner(2)).then(partitionOrHeal(2))
    .then(all { assert(not(canLaunch(st, 2, 1)) and inv_safety), authorize(2) })
    .then(launch(2, 1)).then(partitionOrHeal(2)).then(crashOrRestartOrigin)
    .then(crashOrRestartOrigin).then(partitionOrHeal(2))
    .then(all { assert(not(canLaunch(st, 2, 1)) and inv_safety), finish(2) })
    .then(sealStop(2)).then(save(2)).then(runnerCleanup(2)).then(report(2))
    .then(all { assert(st.result == "finished" and inv_safety), st' = st })

  run abandonedPreparationTest = (st' = initial(true, false))
    .then(offer(2)).then(prepare(2, true)).then(partitionOrHeal(2))
    .then(PREPARE.reps(_ => tickWith(0, 0)))
    .then(all { assert(row(st, 2).removed and inv_safety), takeBack(2) })
    .then(all { assert(st.result == "failed" and inv_safety), st' = st })

  run staleLaunchOnSameRunnerTest = (st' = initial(false, true))
    .then(offer(1)).then(prepare(1, true)).then(authorize(1))
    .then((LEASE + GRACE).reps(_ => tickWith(0, 0))).then(takeBack(1))
    .then(offer(1)).then(prepare(1, true)).then(authorize(1))
    .then(all {
      assert(not(matchesPreparation(st, 1, 1)) and not(canLaunch(st, 1, 1))),
      launch(1, 2),
    })
    .then(all { assert(st.epoch == 2 and inv_safety), st' = st })

  run lateReportTest = (st' = initial(true, false))
    .then(offer(2)).then(prepare(2, true)).then(authorize(2)).then(launch(2, 1)).then(finish(2)).then(sealStop(2))
    .then(save(2)).then(runnerCleanup(2)).then(partitionOrHeal(2))
    .then(SETTLEMENT.reps(_ => tickWith(0, 0)))
    .then(partitionOrHeal(2)).then(report(2))
    .then(all { assert(pending(st) and inv_safety), (LEASE + GRACE - SETTLEMENT).reps(_ => tickWith(0, 0)) })
    .then(takeBack(2)).then(all { assert(st.result == "failed" and inv_safety), st' = st })

  run settlementAfterExecutionExpiryTest = (st' = initial(true, false))
    .then(offer(2)).then(prepare(2, true)).then(authorize(2)).then(launch(2, 1))
    .then((LEASE - 2).reps(_ => tickWith(0, 0))).then(finish(2)).then(sealStop(2))
    .then(3.reps(_ => tickWith(0, 0)))
    .then(all { assert(not(row(st, 2).removed) and inv_safety), save(2) })
    .then(runnerCleanup(2)).then(report(2))
    .then(all { assert(st.result == "finished" and inv_safety), st' = st })

  run enforcerNeedsFailedVerificationTest = (st' = initial(true, false))
    .then(offer(2)).then(prepare(2, true)).then(authorize(2)).then(launch(2, 1)).then(finish(2)).then(sealStop(2))
    .then(all { assert(not(canRevoke(row(st, 2)))), failVerification(2) })
    .then(revokeSettlement(2))
    .then(all { assert(row(st, 2).removed and inv_safety), st' = st })
}
