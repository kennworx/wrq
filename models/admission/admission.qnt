// One host, fixed tests/lent pools, six reusable job slots plus a tracked head.
// CPU units are half pve CPUs; room arithmetic uses hundredths of those units.
// Ledger::admit_if for shared CPUs, optional exclusive lending, quota memory (MiB),
// and the first image check. No counted memory, topology, reclaim, freeze,
// multi-host placement, launch duration, or progress under arbitrary priority streams.
module admission {
  type Job = { cpu: int, priority: int, lent: bool, ready: bool, memory: int, tmpfs: int }
  type Member = { pool: int, cpu: int, use: int, ramp: bool, over: bool, certified: bool, charge: int }
  type Sample = { fast: int, slow: int, staged: int, brake: bool }
  type Memory = { usable: int, poolCap: int, exclusiveCap: int, combinedCap: bool }
  type Start = { grant: int, origin: int, receipt: int, length: int, observed: bool }
  type Clock = { now: int, starts: int -> Start, lastOver: int -> int, history: List[int] }
  type State = { fixed: bool, exclusive: bool, lentCapacity: int, memory: Memory, queue: List[int], jobs: int -> Job,
    running: int -> Member, load: int -> Sample, settling: Set[int], probing: Set[int],
    age: int, ageFirst: bool, fitFirst: bool, reserved: int, tickBit: bool, missed: bool, grantFits: bool,
    reasons: int -> str, silent: Set[int], clock: Clock, overtakes: int, proof: str }
  var s: State

  pure val slots = 0.to(6)
  pure val pools = Set(0, 1)
  // A timed round is 10 seconds. -1 denotes an absent time or the untimed projection.
  pure val rampMax = 30
  pure val confirmLimit = 12
  pure val slowWindow = 6
  pure val settleTicks = 3
  pure val reserveAfter = 60
  pure val waitBound = max(rampMax, max(slowWindow, settleTicks)) + 1
  pure val lowLoad = 40 // 5% of 16 pve CPUs, in hundredths of a model CPU.
  pure val noStart = { grant: -1, origin: -1, receipt: -1, length: 0, observed: false }
  // Route 2 stands for exclusive TLA CPU IDs instead of the lent pool (route 1).
  pure val exclusiveRoute = 2
  pure val empty = { pool: -1, cpu: 0, use: 0, ramp: false, over: false, certified: false, charge: 0 }
  pure val quiet = { fast: 0, slow: 0, staged: 0, brake: false }
  pure val noSample = { ...quiet, fast: -1, slow: -1 }
  pure def sampled(reading) = reading.fast >= 0
  pure val small = { cpu: 2, priority: 0, lent: true, ready: true, memory: 1024, tmpfs: 0 }
  pure val big = { ...small, cpu: 4, ready: false }
  pure val testsCapacity = 8
  def capacity(p) = if (p == 0) testsCapacity else s.lentCapacity
  pure def max(a, b) = if (a > b) a else b
  def eligible(j, p) = j.cpu <= capacity(p) and (p == 0 or j.lent)
  def job(j) = s.jobs.get(j)
  def member(j) = s.running.get(j)
  def members(p) = slots.filter(j => member(j).pool == p)
  def declared(p) = members(p).fold(0, (n, j) => n + member(j).cpu)

  def start(j) = s.clock.starts.get(j)
  // No reclaim in this projection. The attempt clock is usable after a
  // receipt or a measurement; otherwise fall back to the grant. A missing
  // grant in the historical fixture retains the old elapsed-zero fallback.
  def loadElapsed(j) = {
    val a = start(j)
    val origin = if (a.origin >= 0 and (a.receipt >= 0 or a.observed)) a.origin
      else if (a.receipt >= 0) a.receipt else a.grant
    if (origin < 0) 0 else max(0, s.clock.now - origin)
  }
  def beforeGrantDeadline(j) = start(j).grant < 0 or s.clock.now - start(j).grant < rampMax
  def rampActive(j) = beforeGrantDeadline(j) and loadElapsed(j) < start(j).length
  def covered(j) = start(j).receipt >= 0 and s.clock.now - start(j).receipt >= slowWindow
  def startNotInLoad(j) = beforeGrantDeadline(j) and
    (start(j).receipt < 0 or s.clock.now - start(j).receipt < settleTicks)
  def reserves(j) = rampActive(j) or startNotInLoad(j)
  def startupCharge(p, js, reading) = {
    val charged = js.filter(j => reserves(j)).fold(0, (n, j) => n +
      (if (rampActive(j) or not(start(j).observed) or start(j).receipt >= 0)
        max(0, 100 * member(j).cpu - member(j).use) else 0))
    val uncovered = js.filter(j => not(covered(j))).fold(0, (n, j) => n + member(j).use)
    val reflectedUse = js.filter(j => covered(j) and reserves(j)).fold(0, (n, j) => n + member(j).use)
    max(0, 85 * capacity(p) - max(max(reading.fast, reading.slow), reflectedUse)
      - uncovered - charged - reading.staged)
  }
  def settled(p) = if (s.clock.now < 0) not(s.settling.contains(p)) and
    not(members(p).exists(j => member(j).over and member(j).ramp))
  else {
    val last = s.clock.lastOver.get(p)
    (last < 0 or s.clock.now - last >= settleTicks) and
      not(members(p).exists(j => member(j).over and (start(j).receipt < 0 or
        (rampActive(j) and not(start(j).observed)))))
  }

  def room(p) = {
    val reading = s.load.get(p)
    val js = members(p)
    val ramping = js.filter(j => member(j).ramp)
    val covered = js.exclude(ramping).fold(0, (n, j) => n + member(j).use)
    val unmeasured = ramping.fold(0, (n, j) => n + 100 * member(j).cpu)
    if (not(sampled(reading))) -1
    else if (js == Set() and reading == quiet) 100 * capacity(p)
    else if (s.clock.now >= 0) startupCharge(p, js, reading)
    else max(0, 85 * capacity(p) - max(max(reading.fast, reading.slow), covered)
      - unmeasured - reading.staged)
  }

  def declaredFits(j, p) = declared(p) + job(j).cpu <= capacity(p)
  def fits(j, p) = {
    val reading = s.load.get(p)
    eligible(job(j), p) and not(reading.brake) and room(p) >= 100 * job(j).cpu and
      (declaredFits(j, p) or (settled(p) and
        max(reading.fast, reading.slow) < 70 * capacity(p)))
  }
  def choose(j, ps) =
    if (ps.contains(0) and (declaredFits(j, 0) or not(ps.contains(1)) or
        not(declaredFits(j, 1)))) 0
    else if (ps.contains(1)) 1 else -1

  // Queue order is priority then FIFO. The age clock tracks the oldest
  // distinguished submission only; other jobs do not age into reservations.
  def waiting = s.queue.indices().map(i => s.queue.nth(i))
  def before(j, k) = job(j).priority > job(k).priority or
    (job(j).priority == job(k).priority and s.queue.indices().exists(i =>
      s.queue.nth(i) == j and s.queue.indices().exists(l => l > i and s.queue.nth(l) == k)))
  def scanBefore(j, k) = if (s.ageFirst and reservation >= 0 and (j == 0 or k == 0))
    j == 0 and k != 0 else before(j, k)
  def first(js) = js.fold(-1, (a, j) => if (a == -1) j else if (scanBefore(j, a)) j else a)
  def ageLimit = if (s.clock.now < 0 and s.overtakes < 0) 2 else reserveAfter + 1
  def aged = s.age >= ageLimit
  def protect = waiting.contains(0) and aged and (s.fixed or job(0).ready) and
    (s.ageFirst or not(waiting.exists(j => before(j, 0) and (s.fixed or job(j).ready))))
  def fittingHeadRoutes = sharedRoutes.filter(p => fits(0, p) and memoryFits(0, p))
  def reservation = if (not(protect) or not(memoryFits(0, 0))) -1
  else if (s.fitFirst and fittingHeadRoutes != Set()) choose(0, fittingHeadRoutes)
  else if (s.reserved >= 0) s.reserved else {
    val shared = if (s.exclusive) Set(0) else pools
    val candidates = shared.filter(p => eligible(job(0), p) and room(p) >= 0)
    if (not(s.fixed) and shared.exists(p => fits(0, p))) -1
    else if (candidates.contains(1) and (not(candidates.contains(0)) or room(1) > room(0))) 1
    else if (candidates.contains(0)) 0 else -1
  }
  def allowed(j, p) = if (not(scanBefore(0, j)) or reservation < 0 or not(eligible(job(0), p))) true
    else {
      val fitting = s.fitFirst and fittingHeadRoutes.contains(reservation)
      (not(fitting) or charge(0) + charge(j) <= freeMemory) and
        ((fitting and p != reservation) or room(p) >= 100 * (job(0).cpu + job(j).cpu))
    }
  def sharedRoutes = if (s.exclusive) Set(0) else pools
  def cpuRoutes(j) = {
    val shared = sharedRoutes.filter(p => fits(j, p) and allowed(j, p))
    if (s.exclusive and eligible(job(j), exclusiveRoute) and declaredFits(j, exclusiveRoute))
      shared.union(Set(exclusiveRoute)) else shared
  }
  def preferred(j, routes) = {
    val shared = choose(j, routes.intersect(pools))
    if (shared >= 0) shared else if (routes.contains(exclusiveRoute)) exclusiveRoute else -1
  }
  def cap(p) = if (p == exclusiveRoute) s.memory.exclusiveCap else s.memory.poolCap
  def charge(j) = job(j).memory + job(j).tmpfs
  def capFits(j, p) = (if (s.memory.combinedCap) charge(j) else job(j).memory) <= cap(p)
  def heldMemory = slots.fold(0, (total, j) => total + member(j).charge)
  def freeMemory = s.memory.usable - heldMemory
  def memoryFits(j, p) = capFits(j, p) and charge(j) <= freeMemory
  def pin(j) = preferred(j, cpuRoutes(j).filter(p => memoryFits(j, p)))
  def candidates = waiting.filter(j => pin(j) >= 0)

  pure def capReason(p) = if (p == exclusiveRoute) "exclusive cap" else "pool cap"
  pure val genericPoolReason = "tests pool (generic)"
  pure def explains(reason) = reason != "" and reason != genericPoolReason

  // A fresh ledger has no grants or samples. In load mode the old CPU-only
  // pin cannot select a shared route there; !1651's capacity check ignores load.
  def emptyCpuRoutes(j, reading, ignoreLoad) = {
    val shared = sharedRoutes.filter(p => eligible(job(j), p) and (ignoreLoad or sampled(reading)))
    if (s.exclusive and eligible(job(j), exclusiveRoute)) shared.union(Set(exclusiveRoute))
    else shared
  }
  def emptyCapReason(j) = {
    val old = s.memory.combinedCap
    val routes = emptyCpuRoutes(j, noSample, not(old))
    val granted = routes.exists(p => capFits(j, p) and (not(old) or charge(j) <= s.memory.usable))
    val cpuOnly = preferred(j, routes)
    if (job(j).tmpfs == 0 or granted or cpuOnly < 0) ""
    else if (capFits(j, cpuOnly)) "" else capReason(cpuOnly)
  }

  // !1651 compares live CPU routes with and without caps, independently of
  // host pressure, before falling back to the empty-ledger check.
  def waitReason(j, selected) = {
    val routes = cpuRoutes(j)
    val withoutHostPressure = routes.filter(p => capFits(j, p))
    val cpuOnly = preferred(j, routes)
    if (cpuOnly < 0) {
      if (sharedRoutes.exists(p => fits(j, p))) "CPU reservation" else "CPU admission"
    }
    else {
      val capBlocker = if (not(s.memory.combinedCap) and withoutHostPressure == Set()) capReason(cpuOnly)
        else emptyCapReason(j)
      if (capBlocker != "") capBlocker
      else if (charge(j) > freeMemory) "host memory"
      else if (withoutHostPressure == Set()) genericPoolReason
      else if (not(job(j).ready)) "image probe"
      else if (selected < 0) ""
      else if (scanBefore(selected, j)) "queue order" else ""
    }
  }

  pure def base(fixed) = { fixed: fixed, exclusive: false, lentCapacity: 6, queue: [], jobs: slots.mapBy(_ => small),
    running: slots.mapBy(_ => empty), load: pools.mapBy(_ => quiet), settling: Set(), probing: Set(),
    memory: { usable: 20480, poolCap: 8192, exclusiveCap: 10240, combinedCap: false },
    age: 0, ageFirst: false, fitFirst: false, reserved: -1, tickBit: false, missed: false, grantFits: true,
    reasons: slots.mapBy(_ => ""), silent: Set(), overtakes: -1, proof: "off",
    clock: { now: -1, starts: slots.mapBy(_ => noStart), lastOver: pools.mapBy(_ => -1), history: [] } }
  action init = s' = base(true)
  action deployedInit = s' = base(false)
  def remove(j) = s.queue.foldl([], (q, k) => if (k == j) q else q.append(k))
  action submit(j, spec) = all {
    not(waiting.contains(j)), member(j).pool == -1,
    s' = { ...s, queue: s.queue.append(j), jobs: s.jobs.set(j, spec),
      reasons: s.reasons.set(j, ""), age: if (j == 0) 0 else s.age }
  }
  // Record admission-time evidence from the pre-grant state, independent
  // of the selection predicate. An over tag alone cannot justify excess.
  def recordGrant(j, p, decision) = {
    val exclusive = p == exclusiveRoute
    val reading = s.load.get(if (exclusive) 1 else p)
    val over = not(declaredFits(j, p))
    val roomFits = eligible(job(j), p) and (if (exclusive) not(over)
      else not(reading.brake) and room(p) >= 100 * job(j).cpu)
    val certified = not(exclusive) and over and roomFits and
      max(reading.fast, reading.slow) < 70 * capacity(p) and settled(p)
    // In the overtaking projection slot 0 is submitted once, before all arrivals.
    val overtakes = if (s.overtakes >= 0 and waiting.contains(0) and j != 0)
      s.overtakes + 1 else s.overtakes
    { ...decision, queue: remove(j), reserved: if (j == 0) -1 else decision.reserved,
      overtakes: overtakes,
      grantFits: roomFits and (not(over) or certified),
      clock: if (s.clock.now < 0 or exclusive) decision.clock else
        { ...decision.clock, starts: decision.clock.starts.set(j,
          { ...noStart, grant: s.clock.now, length: rampMax }) },
      running: s.running.set(j, { pool: p, cpu: job(j).cpu, use: 0, ramp: not(exclusive),
        over: over, certified: certified, charge: charge(j) }) }
  }

  // One admit_if scan, not a full service tick. Probe deferred candidates
  // before the first ready candidate, then grant that candidate in this scan.
  def scan = {
    val j = first(candidates.filter(k => job(k).ready))
    val probes = candidates.exclude(s.probing).filter(k => not(job(k).ready) and
      (if (j < 0) true else scanBefore(k, j)))
    val leftWaiting = waiting.exclude(Set(j))
    val reasons = slots.mapBy(k => if (leftWaiting.contains(k)) waitReason(k, j) else "")
    val decision = { ...s, age: if (waiting.contains(0) and s.age < ageLimit) s.age + 1 else s.age,
      reserved: reservation, probing: s.probing.union(probes), tickBit: not(s.tickBit),
      reasons: reasons, silent: leftWaiting.filter(k => not(explains(reasons.get(k)))),
      missed: waiting.exists(k => pools.exists(p => declaredFits(k, p) and fits(k, p)) and j != k) }
    if (j < 0) decision else recordGrant(j, pin(j), decision)
  }
  action tick = s' = scan
  action probeReady(j) = all {
    s.probing.contains(j),
    s' = { ...s, probing: s.probing.exclude(Set(j)), jobs: s.jobs.set(j, { ...job(j), ready: true }) }
  }

  action finish(j) = all {
    member(j).pool >= 0,
    s' = { ...s, running: s.running.set(j, empty) }
  }
  action use(j, used) = all {
    member(j).pool >= 0, used >= 0, used < 100 * member(j).cpu,
    s' = { ...s, running: s.running.set(j, { ...member(j), use: used }) }
  }
  pure def reading(cpus, old, fast, slow, staged) = {
    val brake = fast >= 90 * cpus or
      (fast >= 0 and old.brake and (fast > 75 * cpus or slow >= 90 * cpus))
    { fast: fast, slow: slow, staged: staged, brake: brake }
  }
  action sample(p, fast, slow, staged) =
    s' = { ...s, load: s.load.set(p, reading(capacity(p), s.load.get(p), fast, slow, staged)) }
  action reflected(j) = all {
    member(j).ramp,
    s' = { ...s, running: s.running.set(j, { ...member(j), ramp: false }),
      settling: if (member(j).over) s.settling.union(Set(member(j).pool)) else s.settling }
  }
  action settle(p) = s' = { ...s, settling: s.settling.exclude(Set(p)) }

  action step = {
    nondet j = slots.oneOf()
    nondet cpu = Set(1, 2, 4).oneOf()
    nondet priority = Set(0, 1).oneOf()
    nondet lent = Set(false, true).oneOf()
    nondet p = pools.oneOf()
    nondet fast = Set(-1, 0, 100, 300, 600).oneOf()
    nondet slow = Set(-1, 0, 100, 300, 600).oneOf()
    nondet staged = (if (p == 0) Set(0, 100) else Set(0)).oneOf()
    any {
      submit(j, { ...small, cpu: cpu, priority: priority, lent: lent, ready: j != 0 }),
      tick, probeReady(j), finish(j), use(j, 25 * cpu), reflected(j), settle(p),
      all { (fast < 0) == (slow < 0), sample(p, fast, slow, staged) },
    }
  }
  val inv_eligible = slots.forall(j => member(j).pool == -1 or eligible(job(j), member(j).pool))
  // There is no fixed production declaration cap in load mode: the bounded
  // overbook is the sum of the live grants that passed the overbooking path.
  val inv_declarations = pools.forall(p => declared(p) <= capacity(p) +
    members(p).filter(j => member(j).certified).fold(0, (n, j) => n + member(j).cpu))
  val inv_host_memory = heldMemory <= s.memory.usable
  val inv_pool_cap = pools.forall(p => members(p).forall(j => job(j).memory <= s.memory.poolCap))
  val inv_exclusive_cap = members(exclusiveRoute).forall(j => job(j).memory <= s.memory.exclusiveCap)
  // r[verify sched.admission]
  val inv_safety = inv_eligible and inv_declarations and s.grantFits and
    inv_host_memory and inv_pool_cap and inv_exclusive_cap
  val inv_no_silent_wait = s.silent == Set()
  val inv_fits_next_tick = not(s.missed)
  temporal fair = tick.weakFair(s) and slots.forall(j => finish(j).weakFair(s))
  temporal probes_complete = slots.forall(j => probeReady(j).weakFair(s))
  temporal starts_or_explained = tick.weakFair(s) implies slots.forall(j =>
    waiting.contains(j).leadsTo(not(waiting.contains(j)) or explains(s.reasons.get(j))))
  temporal eventually_starts = (fair and probes_complete) implies slots.forall(j =>
    waiting.contains(j).leadsTo(not(waiting.contains(j))))
  temporal head_starts = (fair and probes_complete) implies
    waiting.contains(0).leadsTo(not(waiting.contains(0)))

  // Start with full tests declarations and half-used lent CPUs. Every member
  // ends once per loop, with a fresh same-priority arrival using its slot.
  pure def incident(fixed) = {
    val b = base(fixed)
    { ...b, queue: [0], age: 2, jobs: b.jobs.set(0, big),
      load: b.load.set(1, { ...quiet, fast: 300, slow: 300 }) }
  }
  pure def liveState(fixed) = {
    val b = incident(fixed)
    { ...b, running: slots.mapBy(j =>
      if (1 <= j and j <= 5) { pool: if (j == 5) 1 else 0,
        cpu: 2, use: 130, ramp: false, over: false, certified: false, charge: small.memory }
      else empty) }
  }
  action liveDeployedInit = s' = liveState(false)
  action liveFixedInit = s' = liveState(true)
  // TLC projection: same-priority 2-CPU arrivals, one replacement at a
  // time, fixed readings. After the witness, drain without new arrivals.
  action liveStep = {
    nondet j = 1.to(5).oneOf()
    any {
      tick, probeReady(0), finish(0), finish(j),
      all { member(j).ramp and member(j).use == 0, use(j, 130) },
      all { member(j).use == 130, reflected(j) },
      all {
        waiting == Set(0), not(slots.exists(k => member(k).ramp)),
        submit(j, small),
      },
    }
  }

  // one 8-CPU tests incumbent, an aged 8-CPU head, and a 2-CPU
  // tests-only waiter. The empty lent side still measures 21.9% in the
  // live sample (131 hundredths of a model CPU); a quiet sample opens it.
  pure def idleAlternate(ready) = {
    val b = base(true)
    { ...b, queue: [0, 1], age: 2, ageFirst: true, reserved: 0,
      jobs: b.jobs.set(0, { ...big, ready: ready })
        .set(1, { ...small, cpu: 1, lent: false }),
      running: b.running.set(2, { ...empty, pool: 0, cpu: 4, charge: small.memory }),
      load: b.load.set(0, { ...quiet, fast: 355, slow: 355 })
        .set(1, { ...quiet, fast: 131, slow: 131 }) }
  }
  action idleAlternateInit = {
    nondet ready = Set(false, true).oneOf()
    s' = idleAlternate(ready)
  }
  action idleAlternateStep = any {
    all { s.load.get(1).fast > 0,
      s' = { ...s, load: s.load.set(0, { ...quiet, fast: 395, slow: 395 }).set(1, quiet) } },
    tick,
    probeReady(0),
  }
  action idleAlternateFixedInit = {
    nondet ready = Set(false, true).oneOf()
    s' = { ...idleAlternate(ready), fitFirst: true }
  }
  // Both jobs fit individually and lent has room for both declarations. The
  // younger job still cannot spend the shared memory of the deferred head.
  action alternateMemoryInit = {
    val b = idleAlternate(false)
    s' = { ...b, fitFirst: true,
      memory: { ...b.memory, usable: 3 * small.memory },
      jobs: b.jobs.set(1, { ...small, cpu: 1, memory: 2 * small.memory }),
      load: b.load.set(0, { ...quiet, fast: 275, slow: 275 }).set(1, quiet) }
  }
  val inv_shared_budget_preserved = not(waiting.contains(0) and waiting.contains(1) and
    room(1) >= 100 * (job(0).cpu + job(1).cpu) and charge(0) + charge(1) > freeMemory) or
    scan.running.get(1).pool == -1

  // post-deploy sample: tests busy at 17.2 CPUs, and lent has four IDs
  // but 2.7% load. Round 5.4 hundredths of a model CPU to 5.
  action fourLentIdsInit = {
    val b = idleAlternate(true)
    s' = { ...b, fitFirst: true, lentCapacity: 2, queue: [0],
      jobs: b.jobs.set(0, { ...small, priority: 200 }),
      load: b.load.set(0, { ...quiet, fast: 860, slow: 860 })
        .set(1, { ...quiet, fast: 5, slow: 5 }) }
  }
  action fourLentIdsStep = any {
    all { s.load.get(1).fast > 0, s' = { ...s, load: s.load.set(1, quiet) } },
    tick,
  }
  val inv_four_lent_ids = if (waiting.contains(0)) {
    room(0) == 0 and (if (s.load.get(1).fast > 0)
      room(1) == 165 and scan.running.get(0).pool == -1
    else room(1) == 200 and scan.running.get(0).pool == 1)
  } else true
  // The later screenshot's first-by-priority 4-CPU gate is distinct from
  // the older 8-CPU reserver. At the reported loads the 4-CPU job fits both
  // pools before the reservation; neither pool fits the 8-CPU job.
  action idleAlternateGateInit = {
    val b = idleAlternate(true)
    s' = { ...b, fitFirst: true,
      jobs: b.jobs.set(1, { ...small, priority: 200 }) }
  }
  val inv_partial_room_reserved = if (s.load.get(1).fast == 131 and waiting.contains(0) and waiting.contains(1))
    fittingHeadRoutes == Set() and fits(1, 0) and fits(1, 1) and
      scan.running.get(1).pool == -1 else true
  val inv_available_head_starts = not(waiting.contains(0) and job(0).ready and fittingHeadRoutes != Set()) or
    scan.running.get(0).pool >= 0
  val inv_reservation_uses_fitting_pool = not(waiting.contains(0) and fittingHeadRoutes != Set()) or
    fittingHeadRoutes.contains(reservation)
  // The tests-only waiter cannot consume lent room. It may start during the
  // head's image check when the head already fits lent and both fit in memory.
  val inv_non_delaying_start = not(waiting.contains(0) and not(job(0).ready) and
    waiting.contains(1) and fittingHeadRoutes.contains(1) and fits(1, 0) and
    memoryFits(1, 0) and charge(0) + charge(1) <= freeMemory) or scan.running.get(1).pool == 0

  // A priority stream can still falsify unconditional liveness after !1638.
  action priorityInit = s' = { ...incident(true),
    load: pools.mapBy(_ => quiet), jobs: slots.mapBy(j =>
      if (j == 0) { ...big, ready: true } else { ...small, priority: 1 }) }
  action priorityStep = any { submit(1, { ...small, priority: 1 }), tick, finish(1), finish(0) }

  // A ready tests-only head, then serial tests-only arrivals. The first scan
  // is at age one (10 s); between scans, submit and finish take no clock ticks.
  pure val overtakeBound = reserveAfter
  pure val smallRoomLoad = 85 * 8 - 100 * small.cpu
  pure def overtakeState(age) = {
    val b = base(true)
    { ...b, queue: [0], jobs: b.jobs.set(0, { ...big, ready: true, lent: false }),
      load: b.load.set(0, { ...quiet, fast: smallRoomLoad, slow: smallRoomLoad }),
      age: age, overtakes: 0 }
  }
  action overtakeInit = s' = overtakeState(1)
  action overtakeAgeFirstInit = s' = { ...overtakeState(1), ageFirst: true }
  action overtakeStep = if (not(waiting.contains(0)) or s.overtakes > overtakeBound) s' = s else {
    nondet priority = Set(-1, 0, 1).oneOf()
    any {
      submit(1, { ...small, priority: priority, lent: false }),
      tick,
      finish(1),
      all { aged, sample(0, 0, 0, 0) },
    }
  }
  val inv_bounded_overtakes = s.overtakes <= overtakeBound
  val inv_unreached_start_after_k_overtakes = member(0).pool < 0 or s.overtakes != overtakeBound
  val inv_unreached_start_ahead_of_priority = inv_unreached_start_after_k_overtakes or
    not(waiting.contains(1) and job(1).priority > job(0).priority)

  // Bounded TLC projection: two reusable slots, probe already ready, quiet
  // readings but startup ramps can finish. Explore both lending modes on the fix.
  pure val incidentDemand = { ...big, ready: true, lent: false, memory: 8192, tmpfs: 2624 }
  pure val abovePoolCap = { ...incidentDemand, lent: true, memory: 9216 }
  pure val aboveExclusiveCap = { ...abovePoolCap, memory: 11264 }
  pure def memoryState(combinedCap, exclusive) = {
    val b = base(true)
    { ...b, exclusive: exclusive, memory: { ...b.memory, combinedCap: combinedCap } }
  }
  action memoryDeployedInit = s' = memoryState(true, false)
  action memoryFixedInit = s' = memoryState(false, false)
  action memoryInit = {
    nondet exclusive = Set(false, true).oneOf()
    s' = memoryState(false, exclusive)
  }
  action memoryIncidentStep = any { submit(0, incidentDemand), tick, finish(0) }
  action memoryStep = {
    nondet j = Set(0, 1).oneOf()
    nondet spec = Set(incidentDemand, abovePoolCap, aboveExclusiveCap).oneOf()
    any { submit(j, spec), tick, reflected(j), finish(j) }
  }
  // Six two-CPU starts in tests, none confirmed. The historical burst has one
  // observed start using 0.6 CPU; the proof fixture has no observed starts.
  // Only the legacy replay lacks grant timestamps.
  pure def burst(grant, measured) = {
    val b = base(true)
    { ...b, queue: [0], jobs: slots.mapBy(j => if (j == 0) { ...big, ready: true, lent: false }
        else { ...small, cpu: 1 }),
      load: b.load.set(0, { ...quiet, fast: lowLoad, slow: lowLoad }),
      running: slots.mapBy(j => if (j == 0) empty else
        { ...empty, pool: 0, cpu: 1, use: if (measured and j == 6) 30 else 0, charge: small.memory }),
      clock: { ...b.clock, now: 0, history: [lowLoad, lowLoad, lowLoad, lowLoad, lowLoad, lowLoad],
        starts: slots.mapBy(j => if (j == 0) noStart else
          { ...noStart, grant: grant, origin: if (measured and j == 6) 0 else -1,
            length: rampMax, observed: measured and j == 6 }) } }
  }
  action timedDeployedInit = s' = burst(-1, true)
  action timedPendingInit = s' = burst(0, true)
  action timedDeadlineInit = s' = { ...burst(0, false), proof: "unrequested" }

  // Begin at the last external event that frees room (here, the load drop with
  // confirmation available, or the last confirmation itself on a quiet pool).
  // The past can still include a busy window and a recent overbooked receipt.
  pure def confirmedBurst(rampTicks, priorLoad, initialAge, overbooked) = {
    val b = burst(0, true)
    val last = if (overbooked) 0 else -1
    { ...b, age: initialAge,
      running: b.running.set(6, { ...b.running.get(6), over: overbooked, certified: overbooked }),
      load: b.load.set(0, reading(testsCapacity, { ...quiet, brake: priorLoad >= 720 }, lowLoad,
        (5 * priorLoad + lowLoad) / slowWindow, 0)),
      clock: { ...b.clock, lastOver: b.clock.lastOver.set(0, last),
        history: [priorLoad, priorLoad, priorLoad, priorLoad, priorLoad, lowLoad],
        starts: slots.mapBy(j => if (j == 0) noStart else
          { ...b.clock.starts.get(j), receipt: 0, length: rampTicks }) } }
  }
  action timedConfirmedInit = {
    nondet rampTicks = Set(0, settleTicks, rampMax).oneOf()
    nondet priorLoad = Set(lowLoad, 800).oneOf()
    nondet initialAge = Set(0, reserveAfter).oneOf()
    nondet overbooked = Set(false, true).oneOf()
    s' = confirmedBurst(rampTicks, priorLoad, initialAge, overbooked)
  }

  // A 6-CPU grant at tick 0, observed container start and receipt at tick 20.
  // The confirmed profile stays ramping through tick 29 from that real origin.
  pure val lateAt = 20
  pure val lateProfileLength = 14
  action timedLateInit = {
    val b = burst(0, true)
    s' = { ...b, jobs: b.jobs.set(1, { ...small, cpu: 3 }),
      running: slots.mapBy(j => if (j == 1)
        { ...empty, pool: 0, cpu: 3, charge: small.memory } else empty),
      clock: { ...b.clock, starts: slots.mapBy(j => if (j == 1)
        { ...noStart, grant: 0, length: rampMax } else noStart) } }
  }

  // Fair timed scan: every elapsed interval has one fresh reading and a scan.
  // The scan uses the current sample; next interval's bucket then ages the window.
  def timedNext = if (not(waiting.contains(0)) or s.clock.now >= waitBound) s else {
    val scanned = scan
    val history = s.clock.history.slice(1, slowWindow).append(lowLoad)
    val slow = history.foldl(0, (total, bucket) => total + bucket) / slowWindow
    val now = s.clock.now + 1
    { ...scanned, load: s.load.set(0, reading(testsCapacity, s.load.get(0), lowLoad, slow, 0)),
      clock: { ...scanned.clock, now: now, history: history } }
  }
  action timedStep = s' = timedNext

  // Batch six equal grants and proofs. Verification of the owner and its durable
  // fence is abstracted into the reply; silence or an invalid reply is no action.
  pure val burstMembers = 1.to(6)
  action requestProofTick = {
    val advanced = timedNext
    s' = if (s.proof == "unrequested" and advanced.clock.now == confirmLimit)
      { ...advanced, proof: "requested" } else advanced
  }
  action closeBurst(proof) = all {
    s.proof == "requested",
    proof != "not started" or burstMembers.forall(j => not(start(j).observed)),
    s' = { ...s, proof: proof, queue: s.queue.concat([1, 2, 3, 4, 5, 6]),
      running: burstMembers.fold(s.running, (running, j) => running.set(j, empty)),
      clock: { ...s.clock,
        starts: burstMembers.fold(s.clock.starts, (starts, j) => starts.set(j, noStart)) } }
  }
  action reconcileBurst = all {
    s.proof == "requested",
    s' = { ...s, proof: "running", clock: { ...s.clock,
      starts: burstMembers.fold(s.clock.starts, (starts, j) => starts.set(j,
        { ...start(j), receipt: s.clock.now })) } }
  }
  // Timely proof supplies the burst witness; the other row explores missing,
  // delayed, cleaned-up, non-start and live replies independently of the clock.
  action timedDeadlineStep = if (s.proof == "requested") closeBurst("not started") else requestProofTick
  action timedProofStep = any {
    requestProofTick, closeBurst("not started"), closeBurst("cleaned up"), reconcileBurst,
  }
  action timedLateStep = {
    val advanced = timedNext
    // Install the receipt and first measured use before the scan at tick 20.
    s' = if (s.clock.now == lateAt - 1 and advanced.clock.now == lateAt) {
      ...advanced, running: advanced.running.set(1, { ...member(1), use: 20 }),
      clock: { ...advanced.clock, starts: advanced.clock.starts.set(1,
        { ...start(1), origin: lateAt, receipt: lateAt, length: lateProfileLength, observed: true }) }
    } else advanced
  }
  val inv_bounded_head = s.clock.now < waitBound or member(0).pool >= 0
  val inv_start_proof = if (s.proof == "not started" or s.proof == "cleaned up")
    burstMembers.subseteq(waiting) and burstMembers.forall(j => member(j) == empty)
  else burstMembers.forall(j => member(j).pool == 0 and not(waiting.contains(j)) and
    ((start(j).receipt >= 0) == (s.proof == "running")))
  val inv_start_confirmation_deadline = inv_start_proof and
    (s.clock.now <= confirmLimit or member(0).pool == 0)
  val inv_unreached_proven_head = not(s.proof == "not started" and member(0).pool == 0 and
    s.clock.now == confirmLimit + 1)
  // A grant stops the clock; an early grant cannot reach the expiry witness.
  val inv_unreached_timed_start = not(member(0).pool == 0 and s.clock.now == rampMax + 1)

  val inv_unreached_pool_start = not(slots.exists(j => member(j).pool == 0 and member(j).charge == 10816))
  val inv_unreached_memory_wait = not(slots.exists(j => s.reasons.get(j) == "host memory"))
  val inv_unreached_exclusive_start = not(members(exclusiveRoute).exists(j => job(j).memory > s.memory.poolCap))
}

// One local coordinator and one tests-pool slot. The ready waiter needs the
// whole slot. A runner exit is not the same event as durable settlement.
module admission_service {
  type ServiceView = { running: Set[int], captured: int }
  type Service = { now: int, endedAt: int, ledger: Set[int], list: ServiceView,
    lastScan: int, publicationPending: bool, decision: str, decisionAge: int, grantedAt: int }
  var svc: Service

  pure val incumbent = 0
  pure val waiter = 1
  pure val tickPeriod = 1
  pure val staleAfter = 2
  pure val serviceDeadline = tickPeriod + staleAfter
  pure val horizon = serviceDeadline + staleAfter + 1
  action serviceInit = svc' = { now: 0, endedAt: -1, ledger: Set(incumbent),
    list: { running: Set(incumbent), captured: 0 }, lastScan: 0,
    publicationPending: false, decision: "none", decisionAge: -1, grantedAt: -1 }

  action serviceTime = all { svc.now < horizon, svc' = { ...svc, now: svc.now + 1 } }
  action runnerEnds = all { svc.endedAt < 0, svc' = { ...svc, endedAt: svc.now } }
  pure def capture(at, running) = { running: running, captured: at }
  def snapshotAge = svc.now - svc.list.captured

  // The durable end releases room and publishes before the rest of the pass.
  action settleEnd = all {
    svc.endedAt >= 0 and svc.ledger.contains(incumbent),
    svc' = { ...svc, ledger: Set(), list: capture(svc.now, Set()) },
  }

  // `admit_for_start` sees the live ledger, not `svc.list`. A service pass
  // can be late; the nominal idle interval is not a bound on work in the loop.
  def liveInput = capture(svc.now, svc.ledger)
  action serviceScan = all {
    svc.now - svc.lastScan >= tickPeriod and not(svc.publicationPending),
    val input = liveInput
    val grant = svc.grantedAt < 0 and input.running == Set()
    svc' = { ...svc, lastScan: svc.now, publicationPending: true,
      decision: if (grant) "grant" else if (svc.grantedAt < 0) "wait" else "none",
      decisionAge: svc.now - input.captured,
      grantedAt: if (grant) svc.now else svc.grantedAt,
      ledger: if (grant) Set(waiter) else svc.ledger },
  }
  action publishAfterScan = all {
    svc.publicationPending,
    svc' = { ...svc, list: capture(svc.now, svc.ledger), publicationPending: false },
  }
  action serviceStep = any {
    serviceTime, runnerEnds, settleEnd, serviceScan, publishAfterScan,
    all { svc.now == horizon, svc' = svc },
  }

  val inv_live_admission = svc.decision == "none" or svc.decisionAge <= staleAfter
  val inv_service_deadline = svc.endedAt < 0 or
    (if (svc.grantedAt >= 0) svc.grantedAt else svc.now) - svc.endedAt <= serviceDeadline
  val inv_running_listing = svc.endedAt < 0 or svc.now - svc.endedAt <= staleAfter or
    not(svc.list.running.contains(incumbent))
}

// A separate projection of CPU routing on a known hybrid host. The tests
// pool is full and cannot overbook. TLA ID 1 is efficiency, ID 2 performance;
// each is a complete core. The over-cap declaration has tmpfs and fits the
// exclusive cap. Host memory and load leave room for all otherwise legal pins.
module admission_ids {
  type IdGrant = { route: str, cpuset: Set[int], entry: Set[int] }
  type IdState = { lendPool: bool, lendCi: bool, waiting: Set[int], done: Set[int], grants: int -> IdGrant }
  var ids: IdState

  pure val tlaJob = 0
  pure val quintJob = 1
  pure val capJob = 2
  pure val perfJob = 3
  pure val ciJob = 4
  pure val plainJob = 5
  pure val idJobs = 0.to(5)
  pure val modelJobs = Set(tlaJob, quintJob)
  pure val testsIds = Set(0)
  pure val tlaIds = Set(1, 2)
  pure val performanceIds = Set(2)
  pure val noIds = { route: "none", cpuset: Set(), entry: Set() }
  action idsSetup(shared, ci) = ids' = { lendPool: shared, lendCi: ci, waiting: Set(),
    done: Set(), grants: idJobs.mapBy(_ => noIds) }
  action idsInit = {
    nondet shared = Set(false, true).oneOf()
    nondet ci = Set(false, true).oneOf()
    idsSetup(shared, ci)
  }
  def idGrant(j) = ids.grants.get(j)
  def routedTo(route) = idJobs.filter(j => idGrant(j).route == route)
  def cpusOf(js) = js.fold(Set(), (cpus, j) => cpus.union(idGrant(j).cpuset))
  def idleTla = tlaIds.exclude(cpusOf(routedTo("exclusive")))
  def freeExclusive = idleTla.exclude(cpusOf(routedTo("lent")))
  pure def lowest(cpus) = if (cpus.contains(1)) Set(1) else cpus.intersect(performanceIds)
  pure def idPin(route, cpus) = { route: route, cpuset: cpus, entry: cpus }
  pure def requiredKindFits(j, cpus) = j != perfJob or cpus.subseteq(performanceIds)

  def pickIds(j) = if (modelJobs.contains(j)) {
    val chosen = lowest(freeExclusive)
    if (chosen == Set()) noIds else idPin("exclusive", chosen)
  } else if (ids.lendPool) {
    // One CPU of lent capacity per member; a second share can join two idle IDs.
    if (j == capJob or (j == ciJob and not(ids.lendCi)) or
      not(requiredKindFits(j, idleTla)) or routedTo("lent").size() >= idleTla.size()) noIds
    else idPin("lent", idleTla)
  } else {
    val loan = freeExclusive.intersect(performanceIds)
    if (loan == Set() or ids.waiting.intersect(modelJobs) != Set()) noIds
    else idPin("exclusive", loan)
  }

  action queueId(j) = all {
    not(ids.waiting.union(ids.done).contains(j)) and idGrant(j) == noIds,
    ids' = { ...ids, waiting: ids.waiting.union(Set(j)) },
  }
  action tryId(j) = all {
    ids.waiting.contains(j),
    val grant = pickIds(j)
    if (grant == noIds) ids' = ids else ids' = { ...ids,
      waiting: ids.waiting.exclude(Set(j)), grants: ids.grants.set(j, grant) },
  }
  action endId(j) = all {
    idGrant(j) != noIds,
    ids' = { ...ids, done: ids.done.union(Set(j)), grants: ids.grants.set(j, noIds) },
  }

  // `widen` takes all idle TLA IDs and does not call the entry kind check.
  action growIds = all {
    routedTo("lent").exists(j => idGrant(j).cpuset != idleTla),
    ids' = { ...ids, grants: idJobs.mapBy(j => if (idGrant(j).route == "lent")
      { ...idGrant(j), cpuset: idleTla } else idGrant(j)) },
  }
  action idsStep = {
    nondet j = idJobs.oneOf()
    any { queueId(j), tryId(j), endId(j), growIds, ids' = ids }
  }
  val inv_exclusive_ids = routedTo("exclusive").forall(j => {
    val other = routedTo("lent").union(routedTo("exclusive").exclude(Set(j)))
    idGrant(j).cpuset.intersect(testsIds.union(cpusOf(other))) == Set()
  })
  val inv_lent_entry = routedTo("lent").forall(j => not(modelJobs.contains(j)) and j != capJob and
    (j != ciJob or ids.lendCi) and requiredKindFits(j, idGrant(j).entry))
  val inv_lent_kind_after_growth = routedTo("lent").forall(j => requiredKindFits(j, idGrant(j).cpuset))
}
