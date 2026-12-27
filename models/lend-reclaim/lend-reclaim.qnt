// One host, limit mode, two CPUs per home, three pool jobs (including CI), and
// one TLA or Quint job. Represents wrq-core's Ledger and wrq-coordinator's
// lend_reclaim and overload_freeze. See README.md for the sampling, timing and
// engine assumptions behind the checked admission, exclusion and progress bounds.
module lend_reclaim {
  type Sample = { fast: int, slow: int, forecast: int }
  type Reading = { sample: Sample, brake: bool }
  type Job = { phase: str, ids: Set[int], starting: bool, separate: bool, over: bool, order: int }
  type Control = { phase: str, job: int, delay: int }
  type Gate = { admitted: bool, size: int, declared: int, demand: int,
                fast: int, slow: int, brake: bool, settling: bool }

  pure val general = Set(0, 1)
  pure val tla = Set(2, 3)
  pure val jobs = Set(0, 1, 2)
  pure val ci = 0
  pure def quota(j) = if (j == 2) 1 else 2
  // CPU units are hundredths of one logical CPU. These jobs have clean bursts
  // equal to half their declaration. A missing profile can still raise forecast.
  pure def burst(j) = 50 * quota(j)
  pure val missing = { fast: -1, slow: -1, forecast: 0 }
  pure val quiet = { fast: 10, slow: 20, forecast: 40 }
  pure val busy = { fast: 90, slow: 60, forecast: 120 }
  pure val warm = { fast: 69, slow: 70, forecast: 40 }
  pure val heavy = { fast: 10, slow: 20, forecast: 130 }
  pure val recovery = { fast: 75, slow: 89, forecast: 40 }
  pure val staleHigh = { fast: 75, slow: 90, forecast: 40 }
  pure val samples = Set(missing, quiet, busy, warm, heavy, recovery, staleHigh)
  pure val emptyReading = { sample: missing, brake: false }
  pure val idle = { phase: "idle", job: -1, delay: 0 }
  pure val noGate = { admitted: false, size: 0, declared: 0, demand: 0,
                     fast: -1, slow: -1, brake: false, settling: false }

  var s: { members: int -> Job, tests: Reading, lent: Reading, fresh: bool,
           model: str, ids: Set[int], reclaimAge: int, deadlineAge: int, control: Control,
           settling: Set[bool], freezeOrder: List[int], thawDue: int, thawAge: int, gate: Gate }

  action init = s' = {
    members: jobs.mapBy(_ => { phase: "queued", ids: Set(), starting: false,
                               separate: false, over: false, order: 0 }),
    tests: emptyReading, lent: emptyReading, fresh: false,
    model: "absent", ids: Set(), reclaimAge: 0, deadlineAge: 0, control: idle,
    settling: Set(), freezeOrder: [], thawDue: -1, thawAge: 0, gate: noGate
  }

  def members(phase) = jobs.filter(j => s.members.get(j).phase == phase)
  def frozen = members("frozen")
  def borrowers = members("lent").union(members("moving"))
  def lentIds = if (s.model == "running") tla.exclude(s.ids) else tla
  pure def declarations(js) = js.fold(0, (n, j) => n + quota(j))
  pure def bursts(js) = js.fold(0, (n, j) => n + burst(j))
  pure def max(a, b) = if (a > b) a else b
  pure def known(l) = l.fast >= 0
  pure def observe(before, l) = {
    sample: l,
    brake: if (not(known(l))) false
           else l.fast >= 90 or (before.brake and not(l.fast <= 75 and l.slow < 90))
  }

  // Age an existing obligation even if dispatch takes the wrong branch.
  // Eight abstract rounds leave room for the seven-round successful path.
  // Production measures 60 seconds; these rounds are not seconds.
  pure val deadline = 8
  def escalated = s.model == "reclaim" and s.deadlineAge == deadline
  def elapsed = { ...s, gate: noGate, thawAge: if (s.thawDue < 0) 0 else s.thawAge + 1,
    deadlineAge: if (s.model == "reclaim" and not(escalated)) s.deadlineAge + 1 else s.deadlineAge }

  action sample(lent, l) = all {
    s.model != "reclaim", s.control == idle,
    s' = if (lent) { ...elapsed, lent: observe(s.lent, l) }
         else { ...elapsed, tests: observe(s.tests, l), fresh: known(l),
           thawDue: if (s.thawDue >= 0) s.thawDue else top.fold(-1, (id, j) =>
             if (thawFits(l, j)) j else id) },
  }

  // A reservation from an unreflected start is additive, not part of max().
  def gate(j: int, lent: bool): Gate = {
    val reading = if (lent) s.lent else s.tests
    val l = reading.sample
    val capacity = if (lent) lentIds.size() else general.size()
    val js = members(if (lent) "lent" else "tests")
    val pending = js.filter(k => s.members.get(k).separate)
    { admitted: true, size: capacity, declared: declarations(js) + quota(j),
      demand: max(l.fast * capacity, l.forecast) + bursts(pending) + burst(j),
      fast: l.fast, slow: l.slow, brake: reading.brake,
      settling: s.settling.contains(lent) or pending.exists(k => s.members.get(k).over) }
  }

  pure def fits(j, g) = quota(j) <= g.size and not(g.brake) and
    (g.declared <= g.size or (not(g.settling) and g.fast >= 0 and g.fast < 70 and
                              g.slow < 70 and g.demand <= 85 * g.size))

  def nextFreezeOrder = jobs.fold(0, (n, k) => max(n, s.members.get(k).order)) + 1

  action admit(j, lent) = {
    val g = gate(j, lent)
    all {
      s.model != "reclaim", s.control == idle, frozen == Set(),
      members("queued").contains(j), fits(j, g),
      not(lent) or not(fits(j, gate(j, false))),
      s' = { ...elapsed, gate: g,
             members: s.members.set(j, { phase: if (lent) "lent" else "tests",
               ids: if (lent) lentIds else general,
               starting: true, separate: true, over: g.declared > g.size,
               order: if (not(lent) and g.declared > g.size) nextFreezeOrder else 0 }) }
    }
  }

  def active(j) = members("tests").union(members("lent")).contains(j)
  action started(j) = all {
    s.control == idle, active(j), s.members.get(j).starting,
    s.model != "reclaim" or members("lent").contains(j),
    s' = { ...elapsed, members: s.members.set(j, { ...s.members.get(j), starting: false }),
           settling: if (s.members.get(j).over) s.settling.union(Set(members("lent").contains(j)))
                     else s.settling }
  }

  // This hold belongs to the pool and survives the job's exit or reclaim.
  action settle(lent) = all {
    s.model != "reclaim", s.control == idle, s.settling.contains(lent),
    s' = { ...elapsed, settling: s.settling.exclude(Set(lent)) }
  }

  // Abstract completion of ramp and coverage by the load sample.
  action reflected(j) = all {
    s.model != "reclaim", s.control == idle, active(j),
    not(s.members.get(j).starting), s.members.get(j).separate,
    s' = { ...elapsed, members: s.members.set(j, { ...s.members.get(j), separate: false }) }
  }

  action finish(j) = all {
    s.model != "reclaim", s.control == idle,
    active(j), not(s.members.get(j).starting),
    s' = { ...elapsed, members: s.members.set(j, { ...s.members.get(j), phase: "ended", ids: Set() }) }
  }

  action arrive(ids) = all {
    s.model == "absent", ids.subseteq(tla), ids != Set(),
    s' = { ...elapsed, model: "waiting", ids: ids }
  }

  action modelFreeze = all {
    s.model == "running", s.control == idle,
    // Abstract successful widening as atomic, before any other admission.
    s' = { ...elapsed, model: "modelFrozen", lent: emptyReading,
      members: jobs.mapBy(j => if (borrowers.contains(j)) { ...s.members.get(j), ids: tla }
                               else s.members.get(j)) }
  }

  action requestModelThaw = all {
    s.model == "modelFrozen", s' = { ...elapsed, model: "waitingThaw" }
  }

  // Fresh model admissions obey the tests brake if placement would exceed
  // host declarations; a thaw takes its old IDs and is not a new admission.
  // An unconfirmed direct lent start still holds its launch IDs.
  def modelReady = s.model.in(Set("waiting", "waitingThaw")) and s.control == idle and
    (s.model == "waitingThaw" or ((borrowers == Set() or frozen == Set()) and
      (not(s.tests.brake) or declarations(members("tests").union(borrowers)) +
                           s.ids.size() <= general.size() + tla.size())))

  def startsSettled = borrowers.forall(j => not(s.members.get(j).starting))

  action startModel = all {
    modelReady,
    s' = if (borrowers == Set()) { ...elapsed, model: "running", lent: emptyReading }
         else { ...elapsed, model: "reclaim", reclaimAge: 0 }
  }

  // A move is issued, then confirmed. Until confirmation it can touch both
  // pools. Reclaim is serialized; it doesn't stop or re-admit the borrowers.
  action reclaimRound(j) = all {
    s.model == "reclaim", startsSettled,
    if (members("moving") != Set()) all {
      members("moving").contains(j),
      s' = { ...elapsed, reclaimAge: s.reclaimAge + 1,
             members: s.members.set(j, { ...s.members.get(j), phase: "tests", ids: general,
                                       over: false, separate: true, order: nextFreezeOrder }) },
    } else if (borrowers != Set()) all {
      borrowers.contains(j),
      s' = { ...elapsed, reclaimAge: s.reclaimAge + 1,
             members: s.members.set(j, { ...s.members.get(j), phase: "moving",
                                       ids: general.union(s.members.get(j).ids) }) },
    } else {
      s' = { ...elapsed, model: "running", reclaimAge: 0, deadlineAge: 0, lent: emptyReading }
    },
  }

  // No confirmation (unsettled start or failed/in-flight move) ages only
  // the reporting clock. It cannot change a cpuset or grant the model CPUs.
  action noConfirmation = all {
    s.model == "reclaim", not(startsSettled) or members("moving") != Set(),
    s' = elapsed,
  }

  def newest(js) = js.filter(j => js.forall(k => s.members.get(k).order <= s.members.get(j).order))
  def victims = members("tests").filter(j => s.members.get(j).order > 0 and not(s.members.get(j).starting))
  def canFreeze = s.model != "reclaim" and s.control == idle and s.fresh and
    s.tests.sample.fast >= 90 and declarations(members("tests")) > general.size()
  def top = if (s.freezeOrder.length() == 0) Set()
            else Set(s.freezeOrder.nth(s.freezeOrder.length() - 1))
  // The thaw forecast counts each active member, including unreflected starts.
  // In this abstraction ramps or heavy phases peak at quota; quiet reflected work is at burst.
  def thawFits(l, j) = {
    val forecast = members("tests").fold(0, (sum, k) => {
      val peak = if (s.members.get(k).separate or l == heavy) 100 * quota(k) else burst(k)
      sum + max(peak, burst(k))
    })
    known(l) and l.fast <= 75 and max(l.fast * general.size(), forecast) + burst(j)
      <= 85 * general.size()
  }

  action freeze(j) = all {
    canFreeze, newest(victims).contains(j),
    s' = { ...elapsed, control: { phase: "freeze", job: j, delay: 0 } }
  }

  action thaw(j) = all {
    s.thawDue == j,
    s' = { ...elapsed, control: { phase: "thaw", job: j, delay: 0 } }
  }

  action controlRound(confirm) = {
    val c = s.control
    all {
      c != idle,
      if (confirm) {
        s' = { ...elapsed, control: idle, fresh: false, thawDue: -1, thawAge: 0,
          freezeOrder: if (c.phase == "thaw") s.freezeOrder.slice(0, s.freezeOrder.length() - 1)
                       else s.freezeOrder.append(c.job),
          members: s.members.set(c.job, { ...s.members.get(c.job),
                     phase: if (c.phase == "thaw") "tests" else "frozen" }) }
      } else all {
        c.delay == 0,
        s' = { ...elapsed, control: { ...c, delay: 1 } }
      }
    }
  }

  action step = if (s.model == "reclaim") any {
      { nondet j = jobs.oneOf() any { reclaimRound(j), started(j) } },
      noConfirmation,
    }
    else if (s.control != idle) { nondet ack = Set(false, true).oneOf() controlRound(ack) }
    else if (s.thawDue >= 0) thaw(s.thawDue)
    else any {
      { nondet l = samples.oneOf() nondet lent = Set(false, true).oneOf() sample(lent, l) },
      { nondet j = jobs.oneOf() nondet lent = Set(false, true).oneOf() admit(j, lent) },
      { nondet j = jobs.oneOf() started(j) },
      { nondet j = jobs.oneOf() reflected(j) },
      { nondet lent = Set(false, true).oneOf() settle(lent) },
      { nondet j = jobs.oneOf() finish(j) },
      { nondet ids = tla.powerset().oneOf() arrive(ids) },
      modelFreeze, requestModelThaw, startModel,
      { nondet j = jobs.oneOf() freeze(j) },
    }

  def held(j) = if (frozen.contains(j)) Set() else s.members.get(j).ids
  val inv_exclusive = s.model != "running" or
    (s.ids.subseteq(tla) and jobs.forall(j => held(j).intersect(s.ids) == Set()))
  val inv_reclaim_bound = if (s.model == "reclaim")
    s.reclaimAge + 2 * borrowers.size() - members("moving").size() <= 2 * jobs.size()
    else s.reclaimAge == 0
  val inv_admission_cap = {
    val g = s.gate
    not(g.admitted) or (not(g.brake) and (g.declared <= g.size or
      (g.fast >= 0 and g.fast < 70 and g.slow < 70 and not(g.settling) and g.demand <= 85 * g.size)))
  }
  val inv_thaw_bound = if (s.thawDue < 0) s.thawAge == 0 and s.control.phase != "thaw"
    else top.contains(s.thawDue) and
      (if (s.control == idle) s.thawAge == 0
       else s.control.phase == "thaw" and s.control.job == s.thawDue and
            s.thawAge == 1 + s.control.delay and s.thawAge <= 2)
  // r[verify sched.lend-reclaim]
  val inv_safety = all { inv_exclusive, inv_reclaim_bound, inv_admission_cap, inv_thaw_bound }

  run gateTest = init
    .then(admit(1, false))
    .then(sample(false, warm))
    .expect(not(fits(2, gate(2, false))))
    .then(sample(false, quiet))
    .expect(not(fits(2, gate(2, false)))) // pending start is additive
    .then(started(1))
    .then(reflected(1))
    .then(sample(false, heavy))
    .expect(not(fits(2, gate(2, false)))) // quiet but forecast exceeds headroom
    .then(sample(false, quiet))
    .then(admit(2, false))
    .expect(s.members.get(2).over and inv_safety)

  run earlyFinishTest = init
    .then(admit(2, false))
    .then(started(2))
    .then(reflected(2))
    .then(sample(false, quiet))
    .then(admit(1, false))
    .then(started(1))
    .then(finish(1))
    .expect(not(fits(ci, gate(ci, false))))
    .then(settle(false))
    .then(admit(ci, false))
    .expect(inv_safety)

  run brakeTest = init
    .then(sample(false, busy))
    .then(sample(false, staleHigh))
    .expect(not(fits(0, gate(0, false))))
    .then(admit(ci, true))
    .expect(s.members.get(ci).ids == tla)
    .then(sample(false, recovery))
    .then(admit(1, false))
    .expect(not(s.tests.brake) and inv_safety)

  run reclaimTest = init
    .then(admit(1, false))
    .then(started(1))
    .then(reflected(1))
    .then(sample(false, busy))
    .then(admit(ci, true))
    .then(sample(true, quiet))
    .then(started(ci))
    .then(reflected(ci))
    .then(admit(2, true))
    .then(arrive(Set(2)))
    .then(sample(false, recovery))
    .then(startModel)
    .expect(not(startsSettled))
    .then(started(2))
    .then(reclaimRound(ci))
    .expect(s.model == "reclaim" and members("moving") == Set(ci) and inv_safety)
    .then(reclaimRound(ci))
    .then(reclaimRound(2))
    .then(reclaimRound(2))
    .expect(borrowers == Set() and s.model == "reclaim")
    .then(reclaimRound(2))
    .then(sample(false, busy))
    .expect(s.model == "running" and lentIds == Set(3) and
      declarations(members("tests")) == 5 and victims == Set(ci, 2) and inv_safety)
    .then(freeze(2))
    .then(controlRound(true))
    .then(sample(false, busy))
    .then(freeze(ci))
    .then(controlRound(true))
    .expect(s.model == "running" and s.ids == Set(2) and
      declarations(members("tests")) == 2 and not(canFreeze) and inv_safety)

  run reclaimDeadlineTest = init
    .then(sample(false, busy))
    .then(admit(ci, true))
    .then(sample(true, quiet))
    .then(started(ci))
    .then(reflected(ci))
    .then(admit(2, true))
    .then(arrive(Set(2)))
    .then(startModel)
    .then(noConfirmation).then(noConfirmation).then(noConfirmation).then(noConfirmation)
    .then(noConfirmation).then(noConfirmation).then(noConfirmation).then(noConfirmation)
    .expect(escalated and not(startsSettled) and s.members.get(2).ids == tla)
    .then(started(2))
    .then(reclaimRound(ci))
    .then(reclaimRound(ci))
    .then(reclaimRound(2))
    .then(noConfirmation)
    .then(noConfirmation)
    .expect(escalated and s.members.get(ci).ids == general and s.members.get(2).ids == general.union(tla) and inv_safety)
    .then(reclaimRound(2))
    .then(reclaimRound(2))
    .expect(s.model == "running" and not(escalated) and inv_safety)

  run modelThawTest = init
    .then(arrive(Set(2, 3)))
    .then(startModel)
    .then(modelFreeze)
    .then(sample(false, busy))
    .then(admit(ci, true))
    .then(started(ci))
    .then(requestModelThaw)
    .then(startModel)
    .then(reclaimRound(ci))
    .then(reclaimRound(ci))
    .then(reclaimRound(ci))
    .expect(s.model == "running" and s.ids == tla and lentIds == Set() and inv_safety)

  run freezeTest = init
    .then(admit(2, false))
    .then(started(2))
    .then(reflected(2))
    .then(sample(false, quiet))
    .then(admit(1, false))
    .then(started(1))
    .then(reflected(1))
    .then(settle(false))
    .then(admit(ci, false))
    .then(started(ci))
    .then(sample(false, busy))
    .expect(newest(victims) == Set(ci))
    .then(freeze(ci))
    .then(controlRound(true))
    .expect(not(canFreeze) and s.thawDue < 0)
    .then(sample(false, recovery))
    .expect(s.thawDue < 0) // below resume, but not enough headroom
    .then(sample(false, busy))
    .then(freeze(1))
    .then(controlRound(true))
    .then(sample(false, quiet))
    .expect(s.thawDue == 1 and s.thawAge == 0 and inv_safety)
    .then(step)
    .expect(inv_thaw_bound and s.control.phase == "thaw" and s.control.job == 1)
    .then(controlRound(false))
    .expect(s.thawAge == 2 and inv_safety)
    .then(controlRound(true))
    .expect(s.members.get(1).phase == "tests" and top == Set(ci) and not(s.fresh))
    .then(finish(1))
    .then(sample(false, quiet))
    .then(thaw(ci))
    .then(controlRound(true))
    .expect(frozen == Set() and inv_safety)

  run thawRampTest = init
    .then(admit(1, false))
    .then(started(1))
    .then(reflected(1))
    .then(sample(false, quiet))
    .then(admit(ci, false))
    .then(started(ci))
    .then(reflected(ci))
    .then(settle(false))
    .then(admit(2, false))
    .then(sample(false, busy))
    .then(freeze(ci)) // job 2 is still starting, so cannot be frozen
    .then(controlRound(true))
    .then(finish(1))
    .then(sample(false, quiet))
    .expect(s.thawDue < 0) // job 2 reserves 1 CPU, not its 0.5 CPU burst
    .then(started(2))
    .then(reflected(2))
    .then(sample(false, quiet))
    .then(step)
    .expect(s.control.phase == "thaw" and s.control.job == ci and inv_safety)
}
