// two hosts (one idle), two ordered overbooked jobs (newest is CI).
// Models overload_freeze's per-host decisions, pool_service's post-confirmation
// sample fence, and Runner::set_load_frozen's compare-and-set. Abstracts load
// thresholds/headroom to three fresh values, one successful engine action per
// accepted control, and bounds each job to two accepted controls. No claim about
// convergence during outages, exact CPU use, Docker failures, or time to escape.
module pool_load_freeze {
  type Host = { fresh: str, pending: int, held: Set[int], actual: Set[int],
                rev: int -> int, brake: bool, epoch: int, admitted: bool }
  var hosts: int -> Host

  val idle = { fresh: "unknown", pending: 0, held: Set(), actual: Set(),
               rev: Map(1 -> 0, 2 -> 0), brake: false, epoch: 0, admitted: false }
  action init = hosts' = Map(0 -> idle, 1 -> idle)

  // A positive intent freezes, a negative one thaws. An unanswered request
  // keeps the reservation and prevents another normal decision on that host.
  def victim(h: Host): int = if (not(h.held.contains(2))) 2 else 1
  def top(h: Host): int = if (h.held.contains(1)) 1 else 2
  def jobOf(intent: int): int = if (intent > 0) intent else -intent
  def target(h: Host, intent: int): Set[int] =
    if (intent > 0) h.actual.union(Set(intent)) else h.actual.exclude(Set(-intent))

  // Tag a reply with the confirmation epoch when its sampling window ended.
  action sample(owner: int, load: str, epoch: int): bool = {
    val h = hosts.get(owner)
    all {
      owner != 0 or load != "high",
      epoch <= h.epoch,
      hosts' = hosts.set(owner, { ...h,
        fresh: if (epoch == h.epoch) load else "unknown",
        brake: load == "high" or (load != "room" and h.brake), admitted: false }),
    }
  }

  def canAdmit(h: Host): bool = h.pending == 0 and h.held == Set() and not(h.brake)
  def canThaw(h: Host, job: int): bool = h.fresh == "room" and job == top(h)

  // A tests-pool admission that fits by declaration still requires no hold or brake.
  action admit(owner: int): bool = {
    val h = hosts.get(owner)
    all { canAdmit(h), hosts' = hosts.set(owner, { ...h, admitted: true }) }
  }

  action decide(owner: int, intent: int): bool = {
    val h = hosts.get(owner)
    all {
      h.pending == 0,
      h.rev.get(jobOf(intent)) < 2,
      if (intent > 0) h.fresh == "high" and intent == victim(h) and not(h.held.contains(intent))
      else h.held.contains(-intent) and (canThaw(h, -intent) or intent == -2),
      hosts' = hosts.set(owner, { ...h, pending: intent, fresh: "unknown", admitted: false }),
    }
  }

  action deliver(owner: int, intent: int, revision: int): bool = {
    val h = hosts.get(owner)
    val job = jobOf(intent)
    // Only a pending request can arrive with the current revision. Other
    // arrivals model delayed copies of requests whose revision was consumed.
    all {
      revision < h.rev.get(job) or (intent == h.pending and revision == h.rev.get(job)),
      if (revision < h.rev.get(job)) hosts' = hosts
      else all {
        (intent > 0) != h.actual.contains(job),
        hosts' = hosts.set(owner, { ...h, actual: target(h, intent),
          rev: h.rev.set(job, revision + 1) }),
      },
    }
  }

  action confirm(owner: int): bool = {
    val h = hosts.get(owner)
    all {
      h.pending != 0,
      h.actual == target({ ...h, actual: h.held }, h.pending),
      hosts' = hosts.set(owner, { ...h, held: h.actual, pending: 0, fresh: "unknown",
        epoch: h.epoch + 1, admitted: false }),
    }
  }

  action step = {
    nondet owner = Set(0, 1).oneOf()
    nondet load = Set("high", "low", "room").oneOf()
    nondet intent = Set(1, 2, -1, -2).oneOf()
    nondet revision = Set(0, 1).oneOf()
    nondet sampleEpoch = Set(0, 1, 2, 3, 4).oneOf()
    any {
      sample(owner, load, sampleEpoch),
      admit(owner),
      decide(owner, intent),
      deliver(owner, intent, revision),
      confirm(owner),
      hosts' = hosts, // a lost reply is not a confirmation
    }
  }

  val inv_idle_peer = hosts.get(0).actual == Set() and hosts.get(0).pending == 0
  val inv_confirmation = Set(0, 1).forall(owner => {
    val h = hosts.get(owner)
    h.actual == h.held or (h.pending != 0 and h.actual == target({ ...h, actual: h.held }, h.pending))
  })
  val inv_brake = Set(0, 1).forall(owner => {
    val h = hosts.get(owner)
    not(h.admitted) or (h.pending == 0 and h.actual == Set() and h.held == Set() and not(h.brake))
  })
  // r[verify sched.load-freeze]
  val inv_safety = inv_idle_peer and inv_confirmation and inv_brake

  run delayedLowReplyTest = init
    .then(sample(1, "high", 0))
    .then(decide(1, 2))
    .then(deliver(1, 2, 0))
    .then(confirm(1))
    .then(sample(1, "room", 0))
    .expect(not(canThaw(hosts.get(1), 2)) and not(canAdmit(hosts.get(1))))
    .then(sample(1, "room", 1))
    .expect(canThaw(hosts.get(1), 2) and not(canAdmit(hosts.get(1))))
    .then(decide(1, -2))
    .then(deliver(1, -2, 1))
    .then(confirm(1))
    .then(admit(1))
    .expect(inv_safety)
}
