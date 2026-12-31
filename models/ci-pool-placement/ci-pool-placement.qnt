// Bounded protocol model of manager-owned Forgejo CI provisioning,
// inline CA + registration delivery, runner-local engine socket translation,
// and unpinned CI job spreading across pool hosts (`host1`, `host2`, `host3`).
//
// Proves that custom `docker_socket` and `ca_file` in `[forges.forgejo]`
// never pin CI jobs to the settings host (`host1`), that a newly joined runner
// (`host3`) with no local `ca.crt` or forge secrets runs CI jobs immediately,
// and that CI jobs spread to idle hosts instead of piling onto a busy host.
module ci_pool_placement {
  pure val HOSTS: Set[str] = Set("host1", "host2", "host3")
  pure val CAP: str -> int = Map("host1" -> 2, "host2" -> 2, "host3" -> 2)
  pure val HAS_LOCAL_CA: str -> bool = Map("host1" -> true, "host2" -> true, "host3" -> false)
  pure val HAS_LOCAL_SECRET: str -> bool = Map("host1" -> true, "host2" -> false, "host3" -> false)
  pure val MAX_JOBS: int = 3

  type CiJob = {
    id: int,
    hasRegSecret: bool,
    needsCa: bool,
    hasInlineCa: bool,
    customSocket: bool,
    pinnedHost: str, // "none" when unpinned
    host: str,       // "queued" or one of HOSTS
    usesRunnerSocket: bool,
  }

  var available: str -> bool
  var used: str -> int
  var jobs: int -> CiJob
  var nextId: int
  var placedOnBusyWhileIdleAvailable: bool

  action init = all {
    // host1 and host2 start up; host3 can join dynamically without manager restart.
    available' = Map("host1" -> true, "host2" -> true, "host3" -> false),
    used' = Map("host1" -> 0, "host2" -> 0, "host3" -> 0),
    jobs' = Map(),
    nextId' = 1,
    placedOnBusyWhileIdleAvailable' = false,
  }

  // Dynamic QUIC runner registration (e.g., host3 connects without manager restart).
  action joinHost(h: str): bool = all {
    HOSTS.contains(h),
    not(available.get(h)),
    available' = available.set(h, true),
    used' = used,
    jobs' = jobs,
    nextId' = nextId,
    placedOnBusyWhileIdleAvailable' = placedOnBusyWhileIdleAvailable,
  }

  // Manager provisions a Forgejo CI job. When manager reads registration_secret
  // and (if configured) ca_file inline, the job is unpinned regardless of
  // custom docker_socket or ca_file.
  action provisionCi(hasRegSecret: bool, needsCa: bool, customSocket: bool): bool = {
    val hasInlineCa = needsCa
    val pinned = if (hasRegSecret) "none" else "host1"
    val job: CiJob = {
      id: nextId,
      hasRegSecret: hasRegSecret,
      needsCa: needsCa,
      hasInlineCa: hasInlineCa,
      customSocket: customSocket,
      pinnedHost: pinned,
      host: "queued",
      usesRunnerSocket: false,
    }
    all {
      nextId <= MAX_JOBS,
      jobs' = jobs.put(nextId, job),
      nextId' = nextId + 1,
      available' = available,
      used' = used,
      placedOnBusyWhileIdleAvailable' = placedOnBusyWhileIdleAvailable,
    }
  }

  pure def hostEligible(h: str, j: CiJob, avail: str -> bool, u: str -> int): bool =
    avail.get(h)
      and u.get(h) < CAP.get(h)
      and (j.pinnedHost == "none" or j.pinnedHost == h)

  pure def hasIdleEligible(j: CiJob, avail: str -> bool, u: str -> int): bool =
    HOSTS.exists(h => hostEligible(h, j, avail, u) and u.get(h) == 0)

  // Admit a queued CI job onto the least-loaded eligible host (spread policy).
  action admitJob(id: int, h: str): bool = {
    val j = jobs.get(id)
    val eligible = hostEligible(h, j, available, used)
    val bestLoad = HOSTS.filter(x => hostEligible(x, j, available, used))
      .fold(999, (acc, x) => if (used.get(x) < acc) used.get(x) else acc)
    val idleExists = hasIdleEligible(j, available, used)
    all {
      jobs.keys().contains(id),
      j.host == "queued",
      eligible,
      used.get(h) == bestLoad,
      used' = used.set(h, used.get(h) + 1),
      jobs' = jobs.set(id, { ...j, host: h, usesRunnerSocket: true }),
      available' = available,
      nextId' = nextId,
      placedOnBusyWhileIdleAvailable' = (placedOnBusyWhileIdleAvailable or (idleExists and used.get(h) > 0)),
    }
  }

  // Finish a running CI job and release its slot.
  action finishJob(id: int): bool = {
    val j = jobs.get(id)
    all {
      jobs.keys().contains(id),
      HOSTS.contains(j.host),
      used' = used.set(j.host, used.get(j.host) - 1),
      jobs' = jobs.set(id, { ...j, host: "ended" }),
      available' = available,
      nextId' = nextId,
      placedOnBusyWhileIdleAvailable' = placedOnBusyWhileIdleAvailable,
    }
  }

  action done: bool = all {
    nextId > MAX_JOBS,
    jobs.keys().forall(id => jobs.get(id).host == "ended"),
    available' = available,
    used' = used,
    jobs' = jobs,
    nextId' = nextId,
    placedOnBusyWhileIdleAvailable' = placedOnBusyWhileIdleAvailable,
  }

  action step = any {
    joinHost("host3"),
    nondet hasReg = oneOf(Set(true, false))
    nondet needsCa = oneOf(Set(true, false))
    nondet customSock = oneOf(Set(true, false))
    provisionCi(hasReg, needsCa, customSock),
    nondet id = oneOf(jobs.keys())
    nondet h = oneOf(HOSTS)
    admitJob(id, h),
    nondet id = oneOf(jobs.keys())
    finishJob(id),
    done,
  }

  // Invariant 1: Manager-delivered credentials never pin CI jobs to host1,
  // even when custom docker_socket or ca_file are configured.
  val inv_ci_unpinned =
    jobs.keys().forall(id => {
      val j = jobs.get(id)
      j.hasRegSecret implies j.pinnedHost == "none"
    })

  // Invariant 2: Every running CI job has all runtime inputs on its host
  // (inline secret or host-local secret, inline CA if needed, runner-local socket).
  val inv_no_missing_host_files =
    jobs.keys().forall(id => {
      val j = jobs.get(id)
      HOSTS.contains(j.host) implies (
        (j.hasRegSecret or HAS_LOCAL_SECRET.get(j.host))
        and (j.needsCa implies (j.hasInlineCa or HAS_LOCAL_CA.get(j.host)))
        and j.usesRunnerSocket
      )
    })

  // Invariant 3: A CI job is never placed on a busy host when an idle eligible host exists.
  val inv_spreads_to_idle_hosts = not(placedOnBusyWhileIdleAvailable)

  // Invariant 4: Host capacities are never exceeded or negative.
  val inv_bounded_capacity =
    HOSTS.forall(h => 0 <= used.get(h) and used.get(h) <= CAP.get(h))

  // r[verify ci.pool-placement]
  val inv_safety = all {
    inv_ci_unpinned,
    inv_no_missing_host_files,
    inv_spreads_to_idle_hosts,
    inv_bounded_capacity,
  }

  // Trace 1: Three CI jobs with custom socket + CA spread across host1, host2, and host3.
  run ciJobsSpreadAcrossAllThreeHostsTest = {
    init
      .then(joinHost("host3"))
      .then(provisionCi(true, true, true))
      .then(provisionCi(true, true, true))
      .then(provisionCi(true, true, true))
      .then(admitJob(1, "host1"))
      .then(admitJob(2, "host2"))
      .then(admitJob(3, "host3"))
      .expect(used.get("host1") == 1 and used.get("host2") == 1 and used.get("host3") == 1 and inv_safety)
  }

  // Trace 2: Newly joined host3 (no local ca.crt, no local secret) runs CI job immediately.
  run host3RunsCiWithoutLocalCaFileTest = {
    init
      .then(joinHost("host3"))
      .then(provisionCi(true, true, true))
      .then(admitJob(1, "host3"))
      .expect(jobs.get(1).host == "host3" and not(HAS_LOCAL_CA.get("host3")) and jobs.get(1).hasInlineCa and inv_safety)
  }

  // Trace 3: Custom docker_socket + ca_file never pin to host1 when registration_secret is present.
  run customSocketAndCaNeverPinToSettingsHostTest = {
    init
      .then(provisionCi(true, true, true))
      .expect(jobs.get(1).pinnedHost == "none" and inv_safety)
  }

  // Trace 4: Legacy job without registration_secret stays pinned to host1 (never sent to secret-less host2/host3).
  run legacyMissingSecretStaysPinnedTest = {
    init
      .then(joinHost("host3"))
      .then(provisionCi(false, true, true))
      .expect(jobs.get(1).pinnedHost == "host1")
      .then(admitJob(1, "host1"))
      .expect(jobs.get(1).host == "host1" and inv_safety)
  }
}
