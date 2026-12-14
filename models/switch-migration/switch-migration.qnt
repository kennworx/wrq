// proposed protocol, not a description of deployed wrq.
// 1. State split (store.rs / store_history.rs / store_metrics.rs): fence
// writers and settle in-flight starts; copy the coordinator data (including
// placements, history, samples, archives and ci_handles) and the runner data
// (including instance id, attempts and their paths) into private destinations.
// Validate both against the same snapshot. Publish one durable layout choice,
// not two independently visible renames. Keep the combined source intact.
// Reopen the selected stores and reconcile the preserved placements against
// labeled containers before allowing placement. Before publication recover
// the combined layout; after publication recover only the split layout.
// A retained source is NOT a rollback after new writes.
// 2. Pool (pool_service.rs / runner_service.rs): proposed order is one
// runner at a time, then the coordinator. Require old/new RPC compatibility
// in both directions throughout. Before starting a unit's maintenance, all
// units must be ready. Never place on a down or recovering runner; resume
// placement only after readiness. An unexpected crash is not maintenance.
// 3. Version switch (switch.rs / launcher_isolated.rs / ci_socket.rs):
// before tearing down old control, check all live one-jobs have independent
// proxies that both versions can manage (else refuse). Leave those processes,
// socket inodes and accepted streams alive. Migrate a private ledger, then
// reconcile by host, runner instance and attempt labels. Attach management to
// the existing proxy by exact attempt identity, NOT bind/unlink the pathname
// again. Record each tentative adoption once; no candidate effects on Jobs,
// proxies or admission yet. After candidate validation, durably select the
// schema, version and recovered ownership together. Before that point a
// failure discards the candidate and the old version can reopen unchanged;
// after it, restart the new version and replay reconciliation idempotently.
// Do not try the old binary on the new committed schema.
//
// Bounds: one split, two runner hosts and one coordinator, one schema raise per
// unit; two surviving attempts per runner (one CI with an already-open stream),
// one queued and one ended job, two history rows. Split crashes interrupt the
// migration or reopen operation. Service crashes spare the engine and independent
// proxies; unrelated death of a legacy proxy owner is out of scope. No new
// writes, job completion, RPC details, disk corruption or timing during this
// fixed-cohort check. Durability of the single publication
// decision and exclusive writer fencing are implementation obligations. Safety,
// not eventual success under repeated crashes.
module switch_migration {
  pure val runners = Set(1, 2)
  pure val units = Set(1, 2, 3) // 3 = coordinator only
  pure def attempts(h: int): Set[int] = if (runners.contains(h)) Set(1, 2) else Set()
  pure def instance(h: int): int = 10 + h
  // Attempt numbers are local here, so both the other host and a stale runner
  // on this host can appear to have a matching attempt in a Docker listing.
  type Label = { host: int, runner: int, attempt: int }
  pure def inventory(h: int): Set[Label] = attempts(h).map(a =>
    { host: h, runner: instance(h), attempt: a })
    .union(Set({ host: 3 - h, runner: instance(h), attempt: 1 },
               { host: h, runner: 99, attempt: 1 }))

  type CoordData = { jobs: int -> int, history: Set[str], samples: Set[str],
                     archives: Set[int], handles: Set[int] }
  type RunnerData = int -> { instanceId: int, paths: int -> str }
  pure val source = {
    coord: { jobs: Map(11 -> 1, 12 -> 1, 21 -> 2, 22 -> 2, 30 -> 0, 40 -> -1),
             history: Set("40:first", "40:resumed"), samples: Set("40:peak"),
             archives: Set(11, 12, 21, 22, 30), handles: Set(11, 21) },
    runner: runners.mapBy(h => { instanceId: instance(h),
      paths: Map(1 -> "attempts/ci", 2 -> "attempts/container") }),
  }
  type Split = { phase: str, published: bool, openedAs: str, reconciled: bool,
                 coord: CoordData, runner: RunnerData }
  pure val combined: Split = {
    phase: "combined", published: false, openedAs: "combined", reconciled: true,
    coord: { jobs: Map(), history: Set(), samples: Set(), archives: Set(), handles: Set() },
    runner: Map(),
  }
  var split: Split

  // Preserve the full labels and count repetitions even with identical labels.
  type Unit = { phase: str, version: int, schema: int, working: int,
                tentative: List[Label], adopted: List[Label] }
  var pool: int -> Unit
  // Format 0 is legacy (owned by the predecessor); 1 and 2 are independent.
  // The predecessor knows all three; the target supports only format 1.
  type Socket = { format: int, inode: int, stream: bool }
  var sockets: int -> Socket // keyed by host (attempt 1 is the CI Job)

  pure val initialUnit: Unit = {
    phase: "ready", version: 1, schema: 1, working: 0,
    tentative: List(), adopted: List(),
  }
  pure def initialSockets(format: int): int -> Socket = runners.mapBy(h =>
    { format: if (h == 1) format else 1, inode: 100 + h, stream: true })
  action init = {
    nondet format = Set(0, 1, 2).oneOf()
    all { split' = combined, pool' = units.mapBy(_ => initialUnit), sockets' = initialSockets(format) }
  }
  // The Quint TLA+ exporter cannot use the same action in init and a test trace.
  action initWith(format: int): bool = all {
    split' = combined, pool' = units.mapBy(_ => initialUnit), sockets' = initialSockets(format),
  }

  val layoutReady = Set("combined", "split").contains(split.phase)
  val selectedLayout = if (split.published) "split" else "combined"
  def stores(layout: str): { coord: CoordData, runner: RunnerData } =
    if (layout == "split") { coord: split.coord, runner: split.runner } else source
  val selected = stores(selectedLayout)
  // A placed Job must have an attempt path and a matching labeled container.
  def reconciles(h: int): bool = {
    val opened = stores(split.openedAs)
    val jobs = opened.coord.jobs
    val placed = jobs.keys().filter(j => jobs.get(j) == h)
    if (h == 3) placed == Set()
    else if (not(opened.runner.keys().contains(h))) false
    else {
      val row = opened.runner.get(h)
      val local = row.paths.keys()
      placed == local.map(a => 10 * h + a) and local.forall(a =>
        inventory(h).contains({ host: h, runner: row.instanceId, attempt: a }))
    }
  }

  action splitStep(target: Split): bool = all {
    split' = target, pool' = pool, sockets' = sockets,
  }
  action copyCoordinator = all {
    split.phase == "combined",
    units.forall(h => pool.get(h).phase == "ready"),
    splitStep({ ...split, phase: "copying", openedAs: "none", reconciled: false, coord: source.coord }),
  }
  action copyRunner = all {
    split.phase == "copying",
    splitStep({ ...split, phase: "copied", runner: source.runner }),
  }
  action validateSplit = all {
    split.phase == "copied",
    split.coord == source.coord and split.runner == source.runner,
    splitStep({ ...split, phase: "validated" }),
  }
  action publishSplit = all {
    split.phase == "validated",
    splitStep({ ...split, phase: "reopen", published: true }),
  }
  action crashSplit = {
    val kept = if (split.published) split else combined
    all {
      not(layoutReady),
      splitStep({ ...kept, phase: "reopen", openedAs: "none", reconciled: false }),
    }
  }
  action openSelected = all {
    split.phase == "reopen",
    splitStep({ ...split, phase: "opened", openedAs: selectedLayout }),
  }
  action reconcilePlacements = all {
    split.phase == "opened",
    split.openedAs == selectedLayout,
    units.forall(h => reconciles(h)),
    splitStep({ ...split, phase: "reconciled", reconciled: true }),
  }
  action finishLayout = all {
    split.phase == "reconciled",
    splitStep({ ...split, phase: selectedLayout }),
  }

  action update(h: int, target: Unit): bool = all {
    pool' = pool.set(h, target), split' = split, sockets' = sockets,
  }
  def legacyProxy(h: int): bool = if (runners.contains(h)) sockets.get(h).format == 0 else false
  def proxyCompatible(h: int): bool =
    if (runners.contains(h)) sockets.get(h).format == 1 and sockets.get(h).inode != 0 else true
  def afterOldTeardown(h: int): int -> Socket =
    if (legacyProxy(h)) sockets.set(h, { ...sockets.get(h), inode: 0, stream: false }) else sockets
  def canFence(h: int): bool = and {
    split.phase == "split",
    units.forall(i => pool.get(i).phase == "ready"),
    pool.get(h).version == 1,
    units.filter(i => i < h).forall(i => pool.get(i).version == 2),
    proxyCompatible(h),
  }
  action fence(h: int): bool = all {
    // Refuse before tearing down anything the old process owns.
    canFence(h),
    pool' = pool.set(h, { ...pool.get(h), phase: "fenced" }),
    split' = split,
    sockets' = afterOldTeardown(h),
  }
  action migrate(h: int): bool = all {
    pool.get(h).phase == "fenced",
    update(h, { ...pool.get(h), phase: "recovering", working: 2 }),
  }
  def canAdopt(h: int, label: Label): bool =
    if (pool.get(h).phase != "recovering" or not(runners.contains(h))) false
    else and {
      inventory(h).contains(label),
      label.host == h and label.runner == split.runner.get(h).instanceId,
      split.runner.get(h).paths.keys().contains(label.attempt),
      // CI adoption attaches to the existing proxy; ordinary adoption needs
      // only the matching container. Neither operation starts anything.
      label.attempt != 1 or proxyCompatible(h),
      not(hasAttempt(pool.get(h).tentative, label.attempt)),
    }
  action adopt(h: int, label: Label): bool = {
    val u = pool.get(h)
    all {
      canAdopt(h, label),
      update(h, { ...u, tentative: u.tentative.append(label) }),
    }
  }
  pure def hasAttempt(labels: List[Label], a: int): bool =
    labels.indices().exists(i => labels.nth(i).attempt == a)
  def canValidate(h: int): bool = {
    val u = pool.get(h)
    u.phase == "recovering" and attempts(h).forall(a => hasAttempt(u.tentative, a))
      and proxyCompatible(h)
  }
  action candidateReady(h: int): bool = all {
    canValidate(h),
    update(h, { ...pool.get(h), phase: "validated" }),
  }
  action publishSwitch(h: int): bool = {
    val u = pool.get(h)
    all {
      u.phase == "validated",
      update(h, { ...u, phase: "published", version: 2, schema: u.working,
                  working: 0, adopted: u.tentative, tentative: List() }),
    }
  }
  action resumeServing(h: int): bool = all {
    pool.get(h).phase == "published",
    update(h, { ...pool.get(h), phase: "ready" }),
  }
  action crash(h: int): bool = all {
    layoutReady,
    not(legacyProxy(h)), // Unrelated death of a legacy proxy owner is out of scope.
    pool.get(h).phase != "down",
    update(h, { ...pool.get(h), phase: "down", working: 0, tentative: List() }),
  }
  // Restart abstracts reopening the selected schema and recovering the same
  // labeled attempts before advertising ready. It does not re-publish adoption.
  action restart(h: int): bool = all {
    pool.get(h).phase == "down",
    pool.get(h).version == pool.get(h).schema,
    layoutReady and reconciles(h),
    update(h, { ...pool.get(h), phase: "ready" }),
  }
  action step = any {
    copyCoordinator, copyRunner, validateSplit, publishSplit, crashSplit,
    openSelected, reconcilePlacements, finishLayout,
    nondet h = units.oneOf()
    any {
      fence(h), migrate(h), candidateReady(h), publishSwitch(h), resumeServing(h), crash(h), restart(h),
      nondet label = inventory(h).oneOf()
      adopt(h, label),
    },
  }

  // The predecessor controls only until fenced. The candidate cannot act on
  // containers while tentative; a ready successor owns every surviving attempt.
  pure def validAdoptions(labels: List[Label], expected: Set[Label]): bool =
    labels.indices().forall(i => expected.contains(labels.nth(i))) and
      labels.length() == labels.foldl(Set(), (seen, l) => seen.union(Set(l.attempt))).size()
  val inv_exact_adoption = units.forall(h => {
    val u = pool.get(h)
    val expected = attempts(h).map(a => { host: h, runner: instance(h), attempt: a })
    validAdoptions(u.tentative, expected) and validAdoptions(u.adopted, expected)
      and u.adopted.length() == (u.version - 1) * expected.size()
  })
  val inv_socket_continuity = runners.forall(h => {
    val s = sockets.get(h)
    s.inode == 100 + h and s.stream
  })
  val inv_runnable_schema = units.forall(h => {
    val u = pool.get(h)
    u.version == u.schema and (u.working != 0 implies u.version == 1 and u.working == 2)
  })
  val inv_no_data_loss = selected == source
  val inv_layout_ready = layoutReady implies
    (split.openedAs == selectedLayout and split.reconciled and units.forall(h => reconciles(h)))
  def switching(h: int): bool =
    Set("fenced", "recovering", "validated", "published").contains(pool.get(h).phase)
  val inv_proxy_compatible = runners.forall(h =>
    (switching(h) or pool.get(h).version == 2) implies proxyCompatible(h))
  def placeable(h: int): bool = layoutReady and runners.contains(h)
    and pool.get(3).phase == "ready" and pool.get(h).phase == "ready"
  val inv_pool_order = and {
    units.filter(h => switching(h)).size() <= 1,
    units.forall(h => (switching(h) or pool.get(h).version == 2) implies
      (split.phase == "split" and units.filter(i => i < h).forall(i => pool.get(i).version == 2))),
  }
  val inv_safety = inv_exact_adoption and inv_socket_continuity and inv_runnable_schema
    and inv_no_data_loss and inv_layout_ready and inv_pool_order and inv_proxy_compatible

  action bootLayout = openSelected.then(reconcilePlacements).then(finishLayout)
  action splitState = copyCoordinator.then(copyRunner).then(validateSplit).then(publishSplit).then(bootLayout)
  action adoptBoth(h: int): bool =
    adopt(h, { host: h, runner: instance(h), attempt: 1 })
      .then(adopt(h, { host: h, runner: instance(h), attempt: 2 }))
  action upgradeRunner(h: int): bool =
    fence(h).then(migrate(h)).then(adoptBoth(h)).then(candidateReady(h))
      .then(publishSwitch(h)).then(resumeServing(h))
  action check(ok: bool): bool = all {
    assert(ok and inv_safety), split' = split, pool' = pool, sockets' = sockets,
  }

  action proxyRefuses(format: int): bool = initWith(format).then(splitState)
    .then(check(not(canFence(1)) and placeable(1) and pool.get(1).version == 1))
  run legacyProxyRefusesSwitchTest = proxyRefuses(0)
  run independentProxyRefusesUnsupportedTargetTest = proxyRefuses(2)

  action recoverLayout(wantSplit: bool): bool = crashSplit
    .then(check(split.published == wantSplit and split.openedAs == "none"
      and not(split.reconciled) and not(placeable(1))))
    .then(openSelected).then(check(not(placeable(1))))
    .then(reconcilePlacements).then(check(not(placeable(1))))
    .then(finishLayout).then(check(placeable(1) and placeable(2) and split.published == wantSplit))

  run crashDuringSplitTest = initWith(1)
    .then(copyCoordinator).then(recoverLayout(false))
    .then(copyCoordinator).then(copyRunner).then(recoverLayout(false))
    .then(copyCoordinator).then(copyRunner).then(validateSplit).then(recoverLayout(false))
    .then(copyCoordinator).then(copyRunner).then(validateSplit).then(publishSplit)
    .then(check(not(placeable(1)) and not(placeable(2))))
    .then(openSelected).then(crashSplit)
    .then(openSelected).then(reconcilePlacements).then(recoverLayout(true))

  action recoverOld(h: int): bool = crash(h)
    .then(check(not(placeable(h)) and pool.get(h).schema == 1))
    .then(restart(h)).then(check(placeable(h) and pool.get(h).version == 1))

  run crashBeforeSwitchPublicationTest = initWith(1).then(splitState)
    .then(fence(1)).then(recoverOld(1))
    .then(fence(1)).then(migrate(1)).then(recoverOld(1))
    .then(fence(1)).then(migrate(1)).then(adoptBoth(1)).then(recoverOld(1))
    .then(fence(1)).then(migrate(1)).then(adoptBoth(1)).then(candidateReady(1))
    .then(recoverOld(1)).then(upgradeRunner(1)).then(check(pool.get(1).version == 2))

  pure val ci1 = { host: 1, runner: instance(1), attempt: 1 }
  run labelAndRepeatTest = initWith(1).then(splitState).then(fence(1)).then(migrate(1))
    .then(check(not(canAdopt(1, { ...ci1, host: 2 }))))
    .then(check(not(canAdopt(1, { host: 1, runner: 99, attempt: 1 }))))
    .then(adopt(1, ci1)).then(check(not(canAdopt(1, ci1)) and not(canValidate(1))))
    .then(crash(1)).then(restart(1))
    .then(fence(1)).then(migrate(1)).then(adoptBoth(1)).then(candidateReady(1)).then(publishSwitch(1))
    .then(check(not(placeable(1)) and not(canFence(2))))
    .then(crash(1)).then(restart(1))
    .then(check(pool.get(1).schema == 2 and placeable(1) and not(canFence(1))))

  run poolOrderTest = initWith(1).then(splitState).then(check(not(canFence(2))))
    .then(fence(1)).then(check(not(canFence(2)) and not(placeable(1)) and placeable(2)))
    .then(migrate(1)).then(adoptBoth(1)).then(candidateReady(1)).then(publishSwitch(1)).then(resumeServing(1))
    .then(crash(2)).then(check(not(canFence(2)) and placeable(1) and not(placeable(2))))
    .then(restart(2)).then(check(not(canFence(3)))).then(upgradeRunner(2))
    .then(fence(3)).then(check(not(placeable(1)) and not(placeable(2))))
    .then(migrate(3)).then(candidateReady(3)).then(publishSwitch(3)).then(resumeServing(3))
    .then(check(placeable(1) and placeable(2)))
}
