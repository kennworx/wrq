// at-most-once execution, actor policy, loser cleanup and no late report.
// Two sites, each with one admission slot; two immutable handles, one matching scope.
// apply_ci_poll/ci_handles are abstracted by poll/queue/restart; forgejo_cleanup by cleanup.
// Targeted = Forgejo exact-handle claim with proposed actor check. Other modes model
// label-based assignment. No retries of closed handles, peer placement or concrete APIs.
module forge_claim {
  pure val Sites = Set(0, 1)
  pure val Tasks = Set(0, 1)
  pure val ttl = 2 // two abstract five-minute ticks, not the real poll interval
  type Site = { up: bool, reachable: bool, room: bool, phase: str, target: int,
    view: Set[int], checked: Set[int], memory: int -> int, registered: bool, container: bool }
  type Task = { phase: str, owner: int, runs: int, checked: bool, reports: int, late: bool }
  type State = { mode: str, sites: int -> Site, tasks: int -> Task, snapshot: Set[int] }
  var st: State

  pure val empty = { up: true, reachable: true, room: true, phase: "idle", target: -1,
    view: Set(), checked: Set(), memory: Tasks.mapBy(_ => -1), registered: false, container: false }
  pure def initial(mode: str): State = {
    mode: mode, snapshot: Set(0), sites: Sites.mapBy(_ => empty), tasks: Tasks.mapBy(t => {
      phase: if (t == 0) "waiting" else "absent", owner: -1, runs: 0,
      checked: false, reports: 0, late: false
    })
  }
  def site(s: int): Site = st.sites.get(s)
  def task(t: int): Task = st.tasks.get(t)
  val waiting = Tasks.filter(t => task(t).phase == "waiting")
  pure def accepts(s: int, t: int): bool = t == 0 or s == 1
  def matches(s: int, t: int): bool = st.mode != "restricted" or accepts(s, t)
  def online(s: int): bool = site(s).up and site(s).reachable
  def released(s: int): bool = site(s).phase == "idle" and not(site(s).registered or site(s).container)
  def withSite(s: int, value: Site): State = { ...st, sites: st.sites.set(s, value) }
  action update(s, value) = st' = withSite(s, value)

  action arrive = all {
    task(1).phase == "absent",
    st' = { ...st, tasks: st.tasks.set(1, { ...task(1), phase: "waiting" }) },
  }
  // A complete but stale result can both include old handles and omit newer ones.
  action capture = st' = { ...st, snapshot: waiting }
  action poll(s, fresh) = {
    val view = (if (fresh) waiting else st.snapshot).filter(t => matches(s, t))
    val memory = Tasks.mapBy(t => {
      val age = site(s).memory.get(t)
      if (age == -1) -1 else if (view.contains(t)) 0 else if (age == ttl) -1 else age
    })
    all {
      online(s),
      update(s, { ...site(s), view: view, memory: memory,
        phase: if (site(s).phase == "queued" and not(view.contains(site(s).target)))
          "cancelled" else site(s).phase }),
    }
  }
  action tick = st' = { ...st, sites: Sites.mapBy(s => {
    ...site(s), memory: Tasks.mapBy(t => {
      val age = site(s).memory.get(t)
      if (age >= 0 and age < ttl) age + 1 else age
    })
  }) }

  action queue(s, t) = all {
    st.mode == "targeted", online(s), released(s), site(s).view.contains(t), accepts(s, t),
    site(s).memory.get(t) == -1,
    update(s, { ...site(s), phase: "queued", target: t, memory: site(s).memory.set(t, 0) }),
  }
  // An exact handle can queue without capacity, but neither path provisions without it.
  def mayStart(s: int): bool = online(s) and site(s).room and site(s).phase == "queued"
  action start(s) = all {
    mayStart(s),
    update(s, { ...site(s), phase: "ready", registered: true, container: true }),
  }
  def mayRegister(s: int): bool = st.mode != "targeted" and online(s) and site(s).room and released(s)
    and site(s).view != Set()
    and (st.mode == "unchecked" or site(s).view.forall(t => accepts(s, t)))
  action register(s) = all {
    mayRegister(s),
    update(s, { ...site(s), phase: "ready", checked: site(s).view,
      registered: true, container: true }),
  }
  // Forge claim and execution start are atomic here. No closed handle becomes waiting again.
  action claim(s, t) = all {
    online(s), site(s).phase == "ready", waiting.contains(t),
    if (st.mode == "targeted") site(s).target == t else matches(s, t),
    st' = { ...withSite(s, { ...site(s), phase: "running", target: t }),
      tasks: st.tasks.set(t, { ...task(t), phase: "claimed", owner: s, runs: task(t).runs + 1,
        checked: st.mode != "unchecked" and site(s).checked.contains(t) }) },
  }
  action lose(s) = all {
    online(s), st.mode == "targeted", site(s).phase == "ready",
    not(waiting.contains(site(s).target)),
    update(s, { ...site(s), phase: "cancelled" }),
  }
  action withdraw(s) = all {
    site(s).up, st.mode != "targeted", site(s).phase == "ready",
    update(s, { ...site(s), phase: "cancelled" }),
  }
  action cleanup(s) = all {
    site(s).up, Set("cancelled", "settled").contains(site(s).phase),
    update(s, { ...site(s), phase: "idle", target: -1, checked: Set(),
      registered: false, container: false }),
  }

  action crash(s) = all { site(s).up, update(s, { ...site(s), up: false }) }
  action restart(s) = all {
    not(site(s).up),
    update(s, { ...site(s), up: true, view: Set(),
      memory: Tasks.mapBy(t => if (site(s).memory.get(t) == -1) -1 else 0) }),
  }
  action link(s, reachable) = update(s, { ...site(s), reachable: reachable })
  // Other ledger demand can change; an admitted runner keeps its own reservation.
  action capacity(s, room) = update(s, { ...site(s), room: room })
  action closeLost(t) = all {
    task(t).phase == "claimed", not(site(task(t).owner).reachable),
    st' = { ...st, tasks: st.tasks.set(t, { ...task(t), phase: "lost" }) },
  }
  action finish(s) = all {
    site(s).phase == "running", // a sibling container can finish even if mgr is down
    update(s, { ...site(s), phase: "finished" }),
  }
  action settle(s) = {
    val t = site(s).target
    all {
      online(s), site(s).phase == "finished",
      // The report boundary must check current ownership, not an earlier poll.
      st' = { ...withSite(s, { ...site(s), phase: "settled" }),
        tasks: if (task(t).phase == "claimed" and task(t).owner == s)
          st.tasks.set(t, { ...task(t), phase: "reported", reports: task(t).reports + 1,
            late: task(t).phase == "lost" }) else st.tasks },
    }
  }

  action init = {
    nondet mode = Set("targeted", "precheck", "unchecked", "restricted").oneOf()
    st' = initial(mode)
  }
  action step = {
    nondet s = Sites.oneOf()
    nondet t = Tasks.oneOf()
    any {
      arrive, capture, poll(s, true), poll(s, false), tick, queue(s, t), start(s), register(s),
      claim(s, t), lose(s), withdraw(s), cleanup(s), crash(s), restart(s), link(s, false),
      link(s, true), capacity(s, false), capacity(s, true), closeLost(t), finish(s), settle(s),
    }
  }

  val actorPolicy = Tasks.forall(t => task(t).runs == 0 or accepts(task(t).owner, t))
  val inv_once = Tasks.forall(t => task(t).runs <= 1)
  val inv_actor = (Set("targeted", "restricted").contains(st.mode) implies actorPolicy)
    and Tasks.forall(t => task(t).checked implies accepts(task(t).owner, t))
  val inv_resources = Sites.forall(s => all {
    site(s).registered == site(s).container,
    Set("idle", "queued").contains(site(s).phase) implies not(site(s).container),
    Set("ready", "running", "finished", "settled").contains(site(s).phase) implies site(s).container,
    Set("running", "finished").contains(site(s).phase) implies task(site(s).target).owner == s,
  })
  val inv_reports = Tasks.forall(t => not(task(t).late) and task(t).reports <= 1
    and (task(t).phase == "lost" implies task(t).reports == 0))
  // r[verify ci.forge-claim]
  val inv_safety = inv_once and inv_actor and inv_resources and inv_reports

  // Native table projection: all four modes, but no second handle arrival.
  val resultsBound = task(1).phase == "absent"

  run raceTest = (st' = initial("targeted"))
    .then(poll(0, true)).then(poll(1, true))
    .then(queue(0, 0)).then(queue(1, 0))
    .then(start(0)).then(start(1))
    .then(claim(1, 0)).then(lose(0))
    .expect(site(0).phase == "cancelled" and site(0).container and site(0).registered)
    .then(crash(0)).then(restart(0)).then(cleanup(0))
    .expect(task(0).runs == 1 and released(0) and inv_safety)

  run partitionTest = (st' = initial("targeted"))
    .then(poll(0, true)).then(queue(0, 0)).then(start(0)).then(claim(0, 0))
    .then(link(0, false)).then(crash(0)).then(closeLost(0)).then(finish(0))
    .then(arrive).then(poll(1, true)).then(queue(1, 1)).then(start(1)).then(claim(1, 1))
    .then(restart(0)).then(link(0, true)).then(settle(0)).then(cleanup(0))
    .then(finish(1)).then(settle(1)).then(cleanup(1))
    .expect(task(0).phase == "lost" and task(0).reports == 0 and task(1).reports == 1
      and released(0) and released(1) and inv_safety)

  run handleMemoryTest = (st' = initial("targeted"))
    .then(poll(0, true)).then(queue(0, 0)).then(start(0)).then(claim(0, 0))
    .then(finish(0)).then(settle(0)).then(cleanup(0))
    .then(tick).then(poll(0, false)) // stale positive refreshes the retained handle
    .expect(site(0).memory.get(0) == 0)
    .then(tick).then(crash(0)).then(restart(0))
    .then(tick).then(poll(0, true))
    .expect(site(0).memory.get(0) == 1)
    .then(tick).then(poll(0, true))
    .expect(site(0).memory.get(0) == -1 and inv_safety)

  run staleOmissionTest = (st' = initial("targeted"))
    .then(arrive).then(poll(1, true)).then(queue(1, 1))
    .then(poll(1, false)).then(cleanup(1))
    .then(tick).then(tick).then(poll(1, true))
    .expect(task(1).phase == "waiting" and released(1) and site(1).memory.get(1) == 0
      and inv_safety)

  run saturatedTargetedTest = (st' = initial("targeted"))
    .then(capacity(0, false)).then(poll(0, true)).then(queue(0, 0))
    .expect(online(0) and not(mayStart(0)) and not(site(0).container))
    .then(poll(1, true)).then(queue(1, 0)).then(start(1)).then(claim(1, 0))
    .then(poll(0, true)).then(cleanup(0))
    .expect(task(0).owner == 1 and released(0) and inv_safety)

  run saturatedEphemeralTest = (st' = initial("precheck"))
    .then(capacity(0, false)).then(poll(0, true))
    .expect(online(0) and released(0) and not(mayRegister(0)))
    .then(poll(1, true)).then(register(1)).then(claim(1, 0))
    .expect(task(0).owner == 1 and released(0) and inv_safety)

  run precheckTest = (st' = initial("precheck"))
    .then(poll(0, true)).then(register(0)).then(claim(0, 0))
    .expect(actorPolicy and task(0).checked and inv_safety)

  run skippedPrecheckTest = (st' = initial("unchecked"))
    .then(arrive).then(poll(0, true)).then(register(0)).then(claim(0, 1))
    .expect(not(actorPolicy) and inv_safety)

  run changedQueueTest = (st' = initial("precheck"))
    .then(poll(0, true)).then(register(0)).then(arrive).then(claim(0, 1))
    .expect(not(actorPolicy) and not(task(1).checked) and inv_safety)

  run stalePrecheckTest = (st' = initial("precheck"))
    .then(arrive).then(poll(0, true)).expect(not(mayRegister(0)))
    .then(poll(0, false)).then(register(0)).then(claim(0, 1))
    .expect(not(actorPolicy) and inv_safety)

  run restrictedScopeTest = (st' = initial("restricted"))
    .then(arrive).then(poll(0, true)).then(register(0)).then(claim(0, 0))
    .expect(actorPolicy and task(1).phase == "waiting" and inv_safety)
}
