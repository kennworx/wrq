// Two project namespaces (1, 2) and three jobs (1, 2 in namespace 1; 3 in namespace 2).
// Models wrq-tools-install per-namespace locking ($namespace/.install.lock),
// bounded lock wait (WRQ_TOOLS_LOCK_TIMEOUT_SECS), bounded install attempt
// timeout (WRQ_TOOLS_INSTALL_TIMEOUT_SECS), stalled downloads, and Rust entry
// restoration (guarded_mise TERM trap).
//
// Invariants checked:
// - inv_mutual_exclusion: at most one job holds a given namespace's install lock.
// - inv_namespace_isolation: a stalled or active install in namespace 1 never
//   holds namespace 2's lock or prevents namespace 2's job from acquiring its
//   own lock.
// - inv_bounded_hold: no installing job holds a namespace lock beyond
//   INSTALL_TIMEOUT ticks.
// - inv_bounded_wait: no waiting job waits on a namespace lock beyond
//   LOCK_TIMEOUT ticks.
// - inv_rust_entries_restored: whenever a namespace lock is free, its previous
//   Rust entries are intact (never left missing after a timeout or abort).
//
// Deliberate omissions: install_locked retries up to 3 attempts per cold tool
// (each attempt bounded by INSTALL_TIMEOUT), shared $root/{playwright,quint}
// download caches, and --exec/--heal-only short lock holds.
module tools_install_lock {
  val NAMESPACES = Set(1, 2)
  val JOBS = Set(1, 2, 3)
  val LOCK_TIMEOUT = 2
  val INSTALL_TIMEOUT = 2

  pure def jobNamespace(j: int): int = if (j == 3) 2 else 1

  type Job = {
    phase: str,      // "idle" | "waiting" | "installing" | "done" | "timed_out" | "failed"
    timer: int,      // wait ticks in "waiting", or hold ticks in "installing"
    stalled: bool
  }

  type Namespace = {
    lockOwner: int,          // 0 = free, else job id holding $namespace/.install.lock
    rustEntriesIntact: bool  // public Rust entries usable (restored on exit/timeout)
  }

  type State = {
    jobs: int -> Job,
    ns: int -> Namespace,
    crossNsBlocked: bool
  }

  var st: State

  pure val idleJob = { phase: "idle", timer: 0, stalled: false }
  pure val cleanNs = { lockOwner: 0, rustEntriesIntact: true }

  action init = {
    st' = {
      jobs: JOBS.mapBy(_ => idleJob),
      ns: NAMESPACES.mapBy(_ => cleanNs),
      crossNsBlocked: false,
    }
  }

  // Job tries to acquire its own namespace's lock ($namespace/.install.lock).
  action startOrWait(j: int): bool = {
    val job = st.jobs.get(j)
    val p = jobNamespace(j)
    val space = st.ns.get(p)
    all {
      JOBS.contains(j),
      job.phase == "idle",
      if (space.lockOwner == 0) {
        st' = {
          ...st,
          jobs: st.jobs.set(j, { phase: "installing", timer: 0, stalled: false }),
          ns: st.ns.set(p, { lockOwner: j, rustEntriesIntact: false }),
        }
      } else {
        st' = {
          ...st,
          jobs: st.jobs.set(j, { phase: "waiting", timer: 0, stalled: false }),
          crossNsBlocked: st.crossNsBlocked or (jobNamespace(space.lockOwner) != p),
        }
      }
    }
  }

  // Waiting job acquires its namespace lock once free.
  action acquireWaiting(j: int): bool = {
    val job = st.jobs.get(j)
    val p = jobNamespace(j)
    val space = st.ns.get(p)
    all {
      JOBS.contains(j),
      job.phase == "waiting",
      space.lockOwner == 0,
      st' = {
        ...st,
        jobs: st.jobs.set(j, { phase: "installing", timer: 0, stalled: false }),
        ns: st.ns.set(p, { lockOwner: j, rustEntriesIntact: false }),
      }
    }
  }

  // Active download stalls (e.g., rustup-init stuck at 77 B/s).
  action stallDownload(j: int): bool = {
    val job = st.jobs.get(j)
    all {
      JOBS.contains(j),
      job.phase == "installing",
      not(job.stalled),
      st' = {
        ...st,
        jobs: st.jobs.set(j, { ...job, stalled: true }),
      }
    }
  }

  // Healthy install completes, commits/restores Rust entries, and releases lock.
  action finishInstall(j: int): bool = {
    val job = st.jobs.get(j)
    val p = jobNamespace(j)
    all {
      JOBS.contains(j),
      job.phase == "installing",
      not(job.stalled),
      st.ns.get(p).lockOwner == j,
      st' = {
        ...st,
        jobs: st.jobs.set(j, { phase: "done", timer: 0, stalled: false }),
        ns: st.ns.set(p, { lockOwner: 0, rustEntriesIntact: true }),
      }
    }
  }

  // Bounded install timeout: timeout --signal=TERM terminates stalled mise install,
  // guarded_mise trap restores previous Rust entries, and releases the namespace lock.
  action timeoutInstall(j: int): bool = {
    val job = st.jobs.get(j)
    val p = jobNamespace(j)
    all {
      JOBS.contains(j),
      job.phase == "installing",
      job.timer >= INSTALL_TIMEOUT,
      st.ns.get(p).lockOwner == j,
      st' = {
        ...st,
        jobs: st.jobs.set(j, { phase: "failed", timer: 0, stalled: false }),
        ns: st.ns.set(p, { lockOwner: 0, rustEntriesIntact: true }),
      }
    }
  }

  // Bounded lock wait timeout: flock -w exits 75 instead of hanging forever.
  action timeoutWait(j: int): bool = {
    val job = st.jobs.get(j)
    all {
      JOBS.contains(j),
      job.phase == "waiting",
      job.timer >= LOCK_TIMEOUT,
      st' = {
        ...st,
        jobs: st.jobs.set(j, { phase: "timed_out", timer: 0, stalled: false }),
      }
    }
  }

  // Advance clock by one tick when no timeout is already overdue.
  action tick: bool = {
    val noOverdue = JOBS.forall(j => {
      val job = st.jobs.get(j)
      (job.phase != "installing" or job.timer < INSTALL_TIMEOUT) and
      (job.phase != "waiting" or job.timer < LOCK_TIMEOUT)
    })
    val hasActive = JOBS.exists(j => {
      val ph = st.jobs.get(j).phase
      ph == "installing" or ph == "waiting"
    })
    all {
      noOverdue,
      hasActive,
      st' = {
        ...st,
        jobs: JOBS.mapBy(j => {
          val job = st.jobs.get(j)
          if (job.phase == "installing" or job.phase == "waiting") {
            ...job, timer: job.timer + 1
          } else {
            job
          }
        }),
      }
    }
  }

  pure def isTerminal(phase: str): bool =
    phase == "done" or phase == "failed" or phase == "timed_out"

  // Terminal stutter once every job has settled (keeps real deadlock checks active
  // for all non-terminal states).
  action allSettled: bool = all {
    JOBS.forall(j => isTerminal(st.jobs.get(j).phase)),
    st' = st,
  }

  action step = {
    nondet j = JOBS.oneOf()
    any {
      startOrWait(j),
      acquireWaiting(j),
      stallDownload(j),
      finishInstall(j),
      timeoutInstall(j),
      timeoutWait(j),
      tick,
      allSettled,
    }
  }

  val inv_mutual_exclusion =
    NAMESPACES.forall(p => {
      val holders = JOBS.filter(j => jobNamespace(j) == p and st.jobs.get(j).phase == "installing")
      holders.size() <= 1 and
      (if (st.ns.get(p).lockOwner == 0) holders == Set()
       else holders == Set(st.ns.get(p).lockOwner))
    })

  val inv_namespace_isolation =
    not(st.crossNsBlocked) and
    NAMESPACES.forall(p =>
      st.ns.get(p).lockOwner == 0 or jobNamespace(st.ns.get(p).lockOwner) == p
    )

  val inv_bounded_hold =
    JOBS.forall(j =>
      st.jobs.get(j).phase != "installing" or st.jobs.get(j).timer <= INSTALL_TIMEOUT
    )

  val inv_bounded_wait =
    JOBS.forall(j =>
      st.jobs.get(j).phase != "waiting" or st.jobs.get(j).timer <= LOCK_TIMEOUT
    )

  val inv_rust_entries_restored =
    NAMESPACES.forall(p =>
      st.ns.get(p).lockOwner != 0 or st.ns.get(p).rustEntriesIntact
    )

  // r[verify jobs.tools-lock]
  val inv_safety =
    inv_mutual_exclusion and
    inv_namespace_isolation and
    inv_bounded_hold and
    inv_bounded_wait and
    inv_rust_entries_restored

  // Trace 1: Stalled download in namespace 1 (wrq) never blocks namespace 2 (ruex).
  run crossNamespaceIsolationTest = {
    init
      .then(startOrWait(1))
      .then(stallDownload(1))
      .then(startOrWait(3))
      .expect(st.jobs.get(3).phase == "installing" and st.ns.get(2).lockOwner == 3 and inv_safety)
      .then(finishInstall(3))
      .expect(st.jobs.get(3).phase == "done" and st.ns.get(2).lockOwner == 0 and inv_safety)
  }

  // Trace 2: Stalled download times out, restores Rust entries, and unblocks same-namespace waiter.
  run stalledDownloadTimesOutAndUnblocksWaiterTest = {
    init
      .then(startOrWait(1))
      .then(stallDownload(1))
      .then(startOrWait(2))
      .expect(st.jobs.get(2).phase == "waiting")
      .then(tick)
      .then(tick)
      .then(timeoutInstall(1))
      .expect(st.jobs.get(1).phase == "failed" and st.ns.get(1).lockOwner == 0 and st.ns.get(1).rustEntriesIntact)
      .then(acquireWaiting(2))
      .then(finishInstall(2))
      .expect(st.jobs.get(2).phase == "done" and inv_safety)
  }

  // Trace 3: Waiter times out cleanly after LOCK_TIMEOUT ticks instead of hanging forever.
  run waiterTimesOutBoundedTest = {
    init
      .then(startOrWait(1))
      .then(startOrWait(2))
      .then(tick)
      .then(tick)
      .then(timeoutWait(2))
      .expect(st.jobs.get(2).phase == "timed_out" and inv_safety)
  }

  // Trace 4: Concurrent jobs in same namespace serialize cleanly without overlap.
  run sameNamespaceMutualExclusionTest = {
    init
      .then(startOrWait(1))
      .then(startOrWait(2))
      .expect(st.jobs.get(1).phase == "installing" and st.jobs.get(2).phase == "waiting")
      .then(finishInstall(1))
      .then(acquireWaiting(2))
      .then(finishInstall(2))
      .expect(st.jobs.get(1).phase == "done" and st.jobs.get(2).phase == "done" and inv_safety)
  }

  // Trace 5: Both namespaces install concurrently and complete independently.
  run parallelNamespacesCompleteTest = {
    init
      .then(startOrWait(1))
      .then(startOrWait(3))
      .expect(st.ns.get(1).lockOwner == 1 and st.ns.get(2).lockOwner == 3)
      .then(finishInstall(3))
      .then(finishInstall(1))
      .expect(st.jobs.get(1).phase == "done" and st.jobs.get(3).phase == "done" and inv_safety)
  }
}
