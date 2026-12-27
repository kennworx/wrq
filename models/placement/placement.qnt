// -*- mode: Bluespec; -*-
// Sans-IO multi-user, multi-machine pool placement model for wrq.
//
// Represents crates/wrq-core/src/placement.rs (PlacementEngine over Pool + PlacementPolicy):
// - Two machines ("a" and "b") with separate TLA and general CPU sides and usable memory:
//   * Host "a": 2 TLA CPUs, 4 general CPUs, 10 GiB usable memory.
//   * Host "b": 4 TLA CPUs, 4 general CPUs, 10 GiB usable memory.
// - Multi-user PlacementPolicy:
//   * Owner "me": +50 priority boost, allowed on both "a" and "b", uncapped CPUs.
//   * Owner "other": +0 priority boost, restricted to host "b" only, capped at 2 concurrent CPUs.
//   * CI jobs: +100 priority boost.
// - Per-kind host scoring (PoolHost::score_for):
//   * Container jobs spread by max(general_cpu_pressure, mem_pressure), ignoring TLA load.
//   * TLA jobs pack with best-fit onto the smallest fitting contiguous TLA CPU run.
//   * Equal scores break ties round-robin via tie_break.
// - Priority order: effective priority descending, FIFO within equal priority.
// - Skip-ahead within each side: a smaller job may pass a blocked larger job; a larger
//   or equal job cannot pass a blocked smaller job on the same side.
// - Single-host memory reservations: an aged memory-blocked job reserves memory on at
//   most one eligible host (sticky if already held, else highest free memory).
//
// Bounds: up to 2 submitted jobs per trace, 2 hosts, 2 owners ("me", "other"),
// container cpus in {1, 2}, container memory in {4, 8} GiB, small TLA = 2 CPUs / 4 GiB.
// Deliberate omissions: image readiness probes, volume affinity, lending/reclaim,
// load overbooking, and overload freeze (modeled in admission / lend-reclaim / pool-load-freeze).

module placement {
  pure val HOSTS: Set[str] = Set("a", "b")
  pure val OWNERS: Set[str] = Set("me", "other")
  pure val TLA_CAP: str -> int = Map("a" -> 2, "b" -> 4)
  pure val GEN_CAP: str -> int = Map("a" -> 2, "b" -> 2)
  pure val MEM_CAP: str -> int = Map("a" -> 10, "b" -> 10)
  pure val OTHER_MAX_CPUS: int = 2
  pure val MAX_JOBS: int = 2

  pure val JOB_IDS: List[str] = ["j1", "j2"]

  type JobSpec = {
    id: str,
    owner: str,
    ci: bool,
    kind: str,
    cpus: int,
    mem: int,
  }

  var waiting: Set[str]
  var queue: List[JobSpec]
  var running: str -> Set[str]
  var available: str -> bool
  var tla_used: str -> int
  var general_used: str -> int
  var mem_used: str -> int
  var mem_reserved: str -> Set[str]
  var lent_running: Set[str]
  var jobs: str -> JobSpec
  var next_idx: int
  var tie_break: int

  pure def job_prio(j: JobSpec): int = {
    val base = if (j.kind == "container") 100 else 50
    val owner_boost = if (j.owner == "me") 50 else 0
    val ci_boost = if (j.ci) 100 else 0
    base + owner_boost + ci_boost
  }

  pure def owner_host_allowed(owner: str, h: str): bool =
    if (owner == "other") h == "b" else true

  pure def owner_running_cpus(
    owner: str,
    run_map: str -> Set[str],
    all_jobs: str -> JobSpec
  ): int = {
    val all_running = run_map.get("a").union(run_map.get("b"))
    all_running.fold(0, (acc, id) => {
      val j = all_jobs.get(id)
      if (j.owner == owner) acc + j.cpus else acc
    })
  }

  pure def policy_allows(
    h: str,
    j: JobSpec,
    run_map: str -> Set[str],
    all_jobs: str -> JobSpec
  ): bool =
    owner_host_allowed(j.owner, h) and (
      if (j.owner == "other")
        owner_running_cpus("other", run_map, all_jobs) + j.cpus <= OTHER_MAX_CPUS
      else
        true
    )

  pure def frac(held: int, cap: int): int =
    (held * 1000) / cap

  pure def tla_waiting(wait_set: Set[str], all_jobs: str -> JobSpec): bool =
    wait_set.exists(id => all_jobs.get(id).kind == "tla")

  pure def host_fits_general(h: str, j: JobSpec, gen_u: str -> int): bool =
    j.kind == "container" and gen_u.get(h) + j.cpus <= GEN_CAP.get(h)

  pure def host_fits_lent(
    h: str,
    j: JobSpec,
    wait_set: Set[str],
    tla_u: str -> int,
    all_jobs: str -> JobSpec
  ): bool =
    j.kind == "container"
      and not(tla_waiting(wait_set, all_jobs))
      and tla_u.get(h) + j.cpus <= TLA_CAP.get(h)

  pure def host_fits_cpus(
    h: str,
    j: JobSpec,
    wait_set: Set[str],
    tla_u: str -> int,
    gen_u: str -> int,
    all_jobs: str -> JobSpec
  ): bool =
    if (j.kind == "container")
      host_fits_general(h, j, gen_u) or host_fits_lent(h, j, wait_set, tla_u, all_jobs)
    else
      tla_u.get(h) + j.cpus <= TLA_CAP.get(h)

  pure def host_fits(
    h: str,
    j: JobSpec,
    avail: str -> bool,
    wait_set: Set[str],
    run_map: str -> Set[str],
    tla_u: str -> int,
    gen_u: str -> int,
    mem_u: str -> int,
    res: str -> Set[str],
    all_jobs: str -> JobSpec
  ): bool = {
    val fits_res = res.get(h).forall(rid => {
      val rj = all_jobs.get(rid)
      rid == j.id
        or (rj.kind != j.kind and (j.cpus >= rj.cpus or mem_u.get(h) + j.mem + rj.mem <= MEM_CAP.get(h)))
    })
    avail.get(h)
      and policy_allows(h, j, run_map, all_jobs)
      and host_fits_cpus(h, j, wait_set, tla_u, gen_u, all_jobs)
      and mem_u.get(h) + j.mem <= MEM_CAP.get(h)
      and fits_res
  }

  pure def primary_score(
    h: str,
    j: JobSpec,
    tla_u: str -> int,
    gen_u: str -> int,
    mem_u: str -> int
  ): int = {
    val mp = frac(mem_u.get(h), MEM_CAP.get(h))
    if (j.kind == "container") {
      val gp = frac(gen_u.get(h), GEN_CAP.get(h))
      if (gp >= mp) gp else mp
    } else {
      TLA_CAP.get(h) - tla_u.get(h)
    }
  }

  pure def secondary_score(
    h: str,
    j: JobSpec,
    tla_u: str -> int,
    mem_u: str -> int
  ): int = {
    val mp = frac(mem_u.get(h), MEM_CAP.get(h))
    if (j.kind == "container") mp
    else {
      val tp = frac(tla_u.get(h), TLA_CAP.get(h))
      if (tp >= mp) tp else mp
    }
  }

  pure def host_tie_rank(h: str, tb: int): int = {
    val idx = if (h == "a") 0 else 1
    (idx + 2 - (tb % 2)) % 2
  }

  pure def host_better(
    h1: str,
    h2: str,
    j: JobSpec,
    tla_u: str -> int,
    gen_u: str -> int,
    mem_u: str -> int,
    tb: int
  ): bool = {
    val p1 = primary_score(h1, j, tla_u, gen_u, mem_u)
    val p2 = primary_score(h2, j, tla_u, gen_u, mem_u)
    if (p1 != p2) p1 < p2
    else {
      val s1 = secondary_score(h1, j, tla_u, mem_u)
      val s2 = secondary_score(h2, j, tla_u, mem_u)
      if (s1 != s2) s1 < s2
      else host_tie_rank(h1, tb) < host_tie_rank(h2, tb)
    }
  }

  // Stable priority-descending queue ordering matching Pool::ordered.
  pure def ordered_queue(q: List[JobSpec]): List[JobSpec] =
    q.select(j => job_prio(j) == 250)
      .concat(q.select(j => job_prio(j) == 200))
      .concat(q.select(j => job_prio(j) == 150))
      .concat(q.select(j => job_prio(j) == 100))
      .concat(q.select(j => job_prio(j) == 50))

  // Check whether job at index `idx` in `ord` is allowed past earlier blocked same-side jobs on host `h`.
  pure def allowed_on_host(
    h: str,
    ord: List[JobSpec],
    idx: int,
    avail: str -> bool,
    wait_set: Set[str],
    run_map: str -> Set[str],
    tla_u: str -> int,
    gen_u: str -> int,
    mem_u: str -> int,
    res: str -> Set[str],
    all_jobs: str -> JobSpec
  ): bool = {
    val target = ord[idx]
    val earlier = range(0, idx)
    val blocked_smaller_or_eq = earlier.foldl(false, (acc, i) => {
      val prev = ord[i]
      acc or (
        policy_allows(h, prev, run_map, all_jobs)
          and prev.kind == target.kind
          and not(host_fits(h, prev, avail, wait_set, run_map, tla_u, gen_u, mem_u, res, all_jobs))
          and target.cpus >= prev.cpus
      )
    })
    not(blocked_smaller_or_eq)
      and host_fits(h, target, avail, wait_set, run_map, tla_u, gen_u, mem_u, res, all_jobs)
  }

  pure def first_admissible_on(
    h: str,
    ord: List[JobSpec],
    avail: str -> bool,
    wait_set: Set[str],
    run_map: str -> Set[str],
    tla_u: str -> int,
    gen_u: str -> int,
    mem_u: str -> int,
    res: str -> Set[str],
    all_jobs: str -> JobSpec
  ): int =
    range(0, ord.length()).foldl(-1, (acc, i) =>
      if (acc != -1) acc
      else if (allowed_on_host(h, ord, i, avail, wait_set, run_map, tla_u, gen_u, mem_u, res, all_jobs)) i
      else -1
    )

  pure def host_memory_blocked_only(
    h: str,
    j: JobSpec,
    avail: str -> bool,
    wait_set: Set[str],
    tla_u: str -> int,
    gen_u: str -> int,
    mem_u: str -> int,
    all_jobs: str -> JobSpec
  ): bool =
    avail.get(h)
      and owner_host_allowed(j.owner, h)
      and host_fits_cpus(h, j, wait_set, tla_u, gen_u, all_jobs)
      and mem_u.get(h) + j.mem > MEM_CAP.get(h)
      and j.mem <= MEM_CAP.get(h)

  // Single target host for memory reservation among policy-eligible available hosts.
  pure def memory_target_host(
    j: JobSpec,
    avail: str -> bool,
    mem_u: str -> int,
    res: str -> Set[str]
  ): str = {
    val a_ok = avail.get("a") and owner_host_allowed(j.owner, "a")
    val b_ok = avail.get("b") and owner_host_allowed(j.owner, "b")
    if (a_ok and not(b_ok)) "a"
    else if (b_ok and not(a_ok)) "b"
    else if (not(a_ok) and not(b_ok)) ""
    else {
      val a_held = res.get("a").contains(j.id)
      val b_held = res.get("b").contains(j.id)
      if (a_held and not(b_held)) "a"
      else if (b_held and not(a_held)) "b"
      else {
        val a_free = MEM_CAP.get("a") - mem_u.get("a")
        val b_free = MEM_CAP.get("b") - mem_u.get("b")
        if (a_free >= b_free) "a" else "b"
      }
    }
  }

  action init = all {
    waiting' = Set(),
    queue' = [],
    running' = Map("a" -> Set(), "b" -> Set()),
    available' = Map("a" -> true, "b" -> true),
    tla_used' = Map("a" -> 0, "b" -> 0),
    general_used' = Map("a" -> 0, "b" -> 0),
    mem_used' = Map("a" -> 0, "b" -> 0),
    mem_reserved' = Map("a" -> Set(), "b" -> Set()),
    lent_running' = Set(),
    jobs' = Map(),
    next_idx' = 0,
    tie_break' = 0,
  }

  action submit_container(owner: str, ci: bool, cpus: int, mem: int): bool = all {
    next_idx < MAX_JOBS,
    val id = JOB_IDS[next_idx]
    val j = { id: id, owner: owner, ci: ci, kind: "container", cpus: cpus, mem: mem }
    all {
      waiting' = waiting.union(Set(id)),
      queue' = queue.append(j),
      jobs' = jobs.put(id, j),
      next_idx' = next_idx + 1,
      running' = running,
      available' = available,
      tla_used' = tla_used,
      general_used' = general_used,
      mem_used' = mem_used,
      mem_reserved' = mem_reserved,
      lent_running' = lent_running,
      tie_break' = tie_break,
    }
  }

  action submit_tla(owner: str): bool = all {
    next_idx < MAX_JOBS,
    val id = JOB_IDS[next_idx]
    val j = { id: id, owner: owner, ci: false, kind: "tla", cpus: 2, mem: 4 }
    all {
      waiting' = waiting.union(Set(id)),
      queue' = queue.append(j),
      jobs' = jobs.put(id, j),
      next_idx' = next_idx + 1,
      running' = running,
      available' = available,
      tla_used' = tla_used,
      general_used' = general_used,
      mem_used' = mem_used,
      mem_reserved' = mem_reserved,
      lent_running' = lent_running,
      tie_break' = tie_break,
    }
  }

  action admit: bool = {
    val ord = ordered_queue(queue)
    val idx_a = first_admissible_on("a", ord, available, waiting, running, tla_used, general_used, mem_used, mem_reserved, jobs)
    val idx_b = first_admissible_on("b", ord, available, waiting, running, tla_used, general_used, mem_used, mem_reserved, jobs)
    val has_one = idx_a != -1 or idx_b != -1
    val chosen_idx =
      if (idx_a == -1) idx_b
      else if (idx_b == -1) idx_a
      else if (idx_a <= idx_b) idx_a else idx_b
    all {
      has_one,
      val j = ord[chosen_idx]
      val chosen_host =
        if (idx_a == chosen_idx and idx_b == chosen_idx) {
          if (host_better("a", "b", j, tla_used, general_used, mem_used, tie_break)) "a" else "b"
        } else if (idx_a == chosen_idx) "a"
        else "b"
      val use_lent = j.kind == "container" and not(host_fits_general(chosen_host, j, general_used))
      all {
        waiting' = waiting.exclude(Set(j.id)),
        queue' = queue.select(q => q.id != j.id),
        running' = running.set(chosen_host, running.get(chosen_host).union(Set(j.id))),
        tla_used' = if (j.kind == "tla" or use_lent) tla_used.set(chosen_host, tla_used.get(chosen_host) + j.cpus) else tla_used,
        general_used' = if (j.kind == "container" and not(use_lent)) general_used.set(chosen_host, general_used.get(chosen_host) + j.cpus) else general_used,
        mem_used' = mem_used.set(chosen_host, mem_used.get(chosen_host) + j.mem),
        mem_reserved' = Map(
          "a" -> mem_reserved.get("a").exclude(Set(j.id)),
          "b" -> mem_reserved.get("b").exclude(Set(j.id)),
        ),
        lent_running' = if (use_lent) lent_running.union(Set(j.id)) else lent_running,
        tie_break' = (tie_break + 1) % 2,
        available' = available,
        jobs' = jobs,
        next_idx' = next_idx,
      }
    }
  }

  action finish(h: str, id: str): bool = all {
    HOSTS.contains(h),
    running.get(h).contains(id),
    val j = jobs.get(id)
    val was_lent = lent_running.contains(id)
    all {
      running' = running.set(h, running.get(h).exclude(Set(id))),
      tla_used' = if (j.kind == "tla" or was_lent) tla_used.set(h, tla_used.get(h) - j.cpus) else tla_used,
      general_used' = if (j.kind == "container" and not(was_lent)) general_used.set(h, general_used.get(h) - j.cpus) else general_used,
      mem_used' = mem_used.set(h, mem_used.get(h) - j.mem),
      lent_running' = lent_running.exclude(Set(id)),
      waiting' = waiting,
      queue' = queue,
      available' = available,
      mem_reserved' = mem_reserved,
      jobs' = jobs,
      next_idx' = next_idx,
      tie_break' = tie_break,
    }
  }

  action cancel(id: str): bool = all {
    waiting.contains(id),
    waiting' = waiting.exclude(Set(id)),
    queue' = queue.select(q => q.id != id),
    mem_reserved' = Map(
      "a" -> mem_reserved.get("a").exclude(Set(id)),
      "b" -> mem_reserved.get("b").exclude(Set(id)),
    ),
    running' = running,
    available' = available,
    tla_used' = tla_used,
    general_used' = general_used,
    mem_used' = mem_used,
    lent_running' = lent_running,
    jobs' = jobs,
    next_idx' = next_idx,
    tie_break' = tie_break,
  }

  action set_host_available(h: str, avail: bool): bool = all {
    HOSTS.contains(h),
    available.get(h) != avail,
    available' = available.set(h, avail),
    waiting' = waiting,
    queue' = queue,
    running' = running,
    tla_used' = tla_used,
    general_used' = general_used,
    mem_used' = mem_used,
    mem_reserved' = mem_reserved,
    lent_running' = lent_running,
    jobs' = jobs,
    next_idx' = next_idx,
    tie_break' = tie_break,
  }

  action refresh_reservations: bool = {
    val next_a = waiting.filter(id => {
      val j = jobs.get(id)
      val target = memory_target_host(j, available, mem_used, mem_reserved)
      mem_reserved.get("a").contains(id)
        or (target == "a" and host_memory_blocked_only("a", j, available, waiting, tla_used, general_used, mem_used, jobs))
    })
    val next_b = waiting.filter(id => {
      val j = jobs.get(id)
      val target = memory_target_host(j, available, mem_used, mem_reserved)
      mem_reserved.get("b").contains(id)
        or (target == "b" and host_memory_blocked_only("b", j, available, waiting, tla_used, general_used, mem_used, jobs))
    })
    all {
      mem_reserved' = Map("a" -> next_a, "b" -> next_b),
      lent_running' = lent_running,
      waiting' = waiting,
      queue' = queue,
      running' = running,
      available' = available,
      tla_used' = tla_used,
      general_used' = general_used,
      mem_used' = mem_used,
      jobs' = jobs,
      next_idx' = next_idx,
      tie_break' = tie_break,
    }
  }

  action submit_container_step: bool = {
    nondet owner = oneOf(OWNERS)
    nondet ci = oneOf(Set(true, false))
    nondet cpus = oneOf(Set(1, 2))
    nondet mem = oneOf(Set(4, 8))
    submit_container(owner, ci, cpus, mem)
  }

  action submit_tla_step: bool = {
    nondet owner = oneOf(OWNERS)
    submit_tla(owner)
  }

  action finish_step: bool = {
    nondet h = oneOf(HOSTS)
    nondet id = oneOf(running.get(h))
    finish(h, id)
  }

  action cancel_step: bool = {
    nondet id = oneOf(waiting)
    cancel(id)
  }

  action set_host_available_step: bool = {
    nondet h = oneOf(HOSTS)
    nondet avail = oneOf(Set(true, false))
    set_host_available(h, avail)
  }

  action step = any {
    submit_container_step,
    submit_tla_step,
    admit,
    finish_step,
    cancel_step,
    set_host_available_step,
    refresh_reservations,
  }

  // Safety invariants
  val inv_tla_capacity: bool =
    HOSTS.forall(h => tla_used.get(h) >= 0 and tla_used.get(h) <= TLA_CAP.get(h))

  val inv_general_capacity: bool =
    HOSTS.forall(h => general_used.get(h) >= 0 and general_used.get(h) <= GEN_CAP.get(h))

  val inv_memory_capacity: bool =
    HOSTS.forall(h => mem_used.get(h) >= 0 and mem_used.get(h) <= MEM_CAP.get(h))

  val inv_disjoint_waiting_running: bool =
    HOSTS.forall(h => waiting.intersect(running.get(h)) == Set())
      and running.get("a").intersect(running.get("b")) == Set()

  val inv_single_host_reservation: bool =
    mem_reserved.get("a").intersect(mem_reserved.get("b")) == Set()

  val inv_reservations_only_for_waiting: bool =
    HOSTS.forall(h => mem_reserved.get(h).subseteq(waiting))

  val inv_owner_host_restriction: bool =
    running.get("a").forall(id => jobs.get(id).owner != "other")

  val inv_owner_cpu_cap: bool =
    owner_running_cpus("other", running, jobs) <= OTHER_MAX_CPUS

  // r[verify sched.placement]
  val inv_safety: bool = all {
    inv_tla_capacity,
    inv_general_capacity,
    inv_memory_capacity,
    inv_disjoint_waiting_running,
    inv_single_host_reservation,
    inv_reservations_only_for_waiting,
    inv_owner_host_restriction,
    inv_owner_cpu_cap,
  }
}
