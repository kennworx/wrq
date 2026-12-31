// wrq-manager/src/forge/{registration,registration_store,bootstrap}.rs.
// Two admitted attempts contend for one key or use independent keys. Up to
// two pre-existing idle identities and one fresh name per attempt. Check
// serialization, durable exclusive ownership, fail-closed validation, claim
// and cleanup fencing, and safe replay even after reuse. No expiry or fairness.
//
// An ID denotes a unique forge registration (including name and credential).
// Slots 1,2 predate the calls; 3,4 are their fresh names, not creation order.
// The set of idle candidates abstracts vector order; one scan can skip a busy
// identity, discard an unusable one, then reuse another. Assume collision-free
// keys and UUIDs, a private directory, atomic rename, process failure rather
// than power loss, and honest API identity fields. A lost POST can orphan a
// remote registration; no exactly-once remote creation claim. Hidden token
// revocation need not change the metadata. No secret bytes or container I/O;
// forge-registration models delivery and provider-specific settlement details.
module registration_lease {
  pure val jobs = Set(1, 2)
  pure val ids = Set(1, 2, 3, 4)
  pure def fresh(j: int): int = j + 2

  // registration::key: change one component at a time. Label order and
  // duplicates do not matter; exact spelling and membership do.
  pure def key(example) = {
    val labels = if (example == 1) ["x", "linux", "x"]
                 else if (example == 10) ["linux"]
                 else if (example == 11) ["linux", "X"] else ["linux", "x"]
    { provider: example == 2, forge: example == 3, api: example == 4,
      scope: example == 5, group: example == 6, repo: example == 7,
      image: example == 8, jobImage: example == 9,
      labels: labels.indices().map(i => labels.nth(i)) }
  }
  pure def partition(example: int): int = if (key(example) == key(0)) 1 else 2
  type Owner = { attempt: int, nonce: int }
  pure val missing = { attempt: -1, nonce: -1 }
  pure val idle = { attempt: 0, nonce: 0 }
  pure def owner(j: int): Owner = { attempt: j, nonce: 100 + j }
  // receipt: -1 absent, 0 exclusively reserved, positive identity published
  // with owner(j) and the key. seen and dropIds exist only under the lock.
  type Call = {
    phase: str, seen: Set[int], dropIds: Set[int], id: int, receipt: int,
    runner: str, evidence: str,
  }
  pure val waiting = { phase: "wait", seen: Set(), dropIds: Set(), id: 0,
                       receipt: -1, runner: "none", evidence: "none" }
  type State = {
    other: int, calls: int -> Call, pool: int -> Owner, remote: int -> str,
    stale: bool,
  }
  var st: State
  def call(j: int): Call = st.calls.get(j)
  def slot(j: int): int = if (j == 1) 1 else st.other
  def home(i: int): int = if (i == fresh(2)) st.other else 1
  def holds(j: int): bool = Set("scan", "post", "save", "leased", "recorded").contains(call(j).phase)
  def locked(k: int): bool = jobs.exists(j => slot(j) == k and holds(j))
  def candidates(j: int): Set[int] = ids.filter(i => home(i) == slot(j)
    and st.pool.get(i) == idle and not(call(j).seen.contains(i)))
  def present(i: int): bool = Set("active", "revoked").contains(st.remote.get(i))
  pure def initial(example: int, prior: int): State = {
    other: partition(example), calls: jobs.mapBy(_ => waiting), stale: false,
    pool: ids.mapBy(i => if (i <= prior) idle else missing),
    remote: ids.mapBy(i => if (i <= prior) "active" else "none"),
  }
  action begin(example: int, prior: int): bool = st' = initial(example, prior)
  action init = any { begin(1, 0), begin(1, 1), begin(1, 2), begin(7, 1) }
  // Focus the witness searches without changing the transition relation.
  action emptyPool = st' = initial(1, 0)
  action oneIdle = st' = initial(1, 1)
  action move(j: int, c: Call): bool = st' = { ...st, calls: st.calls.set(j, c) }
  action advance(j: int, phase: str): bool = move(j, { ...call(j), phase: phase })

  // bootstrap::reserve before registration_store::lock/load. An exclusive
  // create failure before the file exists leaves the initial state unchanged.
  def mayReserve(j: int): bool = call(j).receipt == -1
  action reserve(j: int): bool = all {
    mayReserve(j), move(j, { ...waiting, phase: "reserved", receipt: 0 }),
  }
  action lock(j: int): bool = all {
    call(j).phase == "reserved", not(locked(slot(j))), advance(j, "scan"),
  }
  // External changes between uses, sampled just before the validation GET.
  // Deletion and detectable identity drift are permanent for this old name.
  action change(j: int, i: int, status: str): bool = all {
    call(j).phase == "scan", candidates(j).contains(i), present(i),
    st' = { ...st, remote: st.remote.set(i, status) },
  }
  // Pool::select. An unavailable API is *not* Busy or Retired: it aborts
  // the entire acquisition (abort below), discarding all unsaved changes.
  action validate(j: int, i: int, busy: bool): bool = {
    val c = call(j)
    all {
      c.phase == "scan", candidates(j).contains(i),
      if (present(i) and not(busy)) move(j, { ...c, phase: "save", id: i })
      else move(j, { ...c, seen: c.seen.union(Set(i)),
        dropIds: if (present(i)) c.dropIds else c.dropIds.union(Set(i)) }),
    }
  }
  action post(j: int): bool = all {
    call(j).phase == "scan", candidates(j).size() == 0,
    st' = { ...st, calls: st.calls.set(j, { ...call(j), phase: "post" }),
            remote: st.remote.set(fresh(j), "pending") },
  }
  // The remote side may commit even after the caller has failed or crashed.
  action complete(j: int): bool = all {
    st.remote.get(fresh(j)) == "pending",
    st' = { ...st, remote: st.remote.set(fresh(j),
      if (call(j).phase == "post") "active" else "late") },
  }
  action reply(j: int, i: int): bool = all {
    call(j).phase == "post", st.remote.get(fresh(j)) == "active",
    // A duplicated ID in the retained vector is not a new registration.
    if (st.pool.get(i) != missing and not(call(j).dropIds.contains(i)))
      move(j, { ...waiting, phase: "failed", receipt: 0 })
    else all { i == fresh(j), move(j, { ...call(j), phase: "save", id: i }) },
  }
  // registration::acquire/store::save: a single pool rename installs the
  // lease AND any retirements. No other key's vector participates.
  action save(j: int): bool = {
    val c = call(j)
    all {
      c.phase == "save",
      st' = { ...st, pool: ids.mapBy(i => if (i == c.id) owner(j)
        else if (c.dropIds.contains(i)) missing else st.pool.get(i)),
        calls: st.calls.set(j, { ...c, phase: "leased", seen: Set(), dropIds: Set() }) },
    }
  }
  // Sync the pool and its parents before bootstrap::record; the receipt's
  // own directory sync still separates its rename from returning the secret.
  action record(j: int): bool = all {
    call(j).phase == "leased", move(j, { ...call(j), phase: "recorded", receipt: call(j).id }),
  }
  action handoff(j: int): bool = all { call(j).phase == "recorded", advance(j, "ready") }
  // Process failure or API/disk error before publication, including lost
  // replies, failed load/write, and failure on either side of either rename.
  // After restart only the files survive. id in a stranded call is history
  // for the invariants, not a way to reconstruct a lost receipt or credential.
  action abort(j: int): bool = all {
    holds(j) or Set("reserved", "ready").contains(call(j).phase),
    if (Set("leased", "recorded", "ready").contains(call(j).phase)) advance(j, "stranded")
    else move(j, { ...waiting, phase: "failed", receipt: 0 }),
  }

  // cluster/pool_service/admission.rs:472-495. Losing a reply, including a
  // manager restart, cannot retract an in-flight call or prove non-start.
  action send(j: int): bool = all {
    call(j).phase == "ready", move(j, { ...call(j), phase: "sent", runner: "flight" }),
  }
  action loseReply(j: int): bool = all { call(j).phase == "sent", advance(j, "uncertain") }
  action refuse(j: int): bool = all {
    call(j).phase == "sent", call(j).runner == "flight",
    move(j, { ...call(j), phase: "proved", runner: "refused", evidence: "nonstart" }),
  }
  action progress(j: int): bool = {
    val r = call(j).runner
    all {
      Set("flight", "running", "ended").contains(r),
      move(j, { ...call(j), runner: if (r == "flight") "running"
        else if (r == "running") "ended" else "cleaned" }),
    }
  }
  // github_launch::read_outcome / gitea_launch::read_outcome. The read is
  // the result of bounded retries. 'wrongName' concerns GitHub; Gitea binds
  // the ID. A revoked credential can start a container but cannot claim.
  action observe(j: int, read: str): bool = {
    val c = call(j)
    val job = if (read == "wrongJob") 3 else j
    val id = if (read == "wrongId" or (c.id > 0 and st.remote.get(c.id) == "revoked")) 0 else c.id
    val exact = job == j and id == c.receipt and read != "wrongName"
      and not(Set("unavailable", "pending").contains(read))
    all {
      Set("sent", "uncertain").contains(c.phase), c.runner == "cleaned",
      move(j, { ...c, phase: if (exact) "proved" else "stranded",
        evidence: if (read == "terminal" and id > 0) "terminal" else "unknown" }),
    }
  }
  // Receipt::release reads and conditionally replaces under the same lock.
  // A failed read/write before rename leaves the old lease. After rename
  // it may already be idle even if directory sync or the reply fails.
  pure def matches(saved: Owner, supplied: Owner, id: int, name: int, entry: int): bool =
    saved == supplied and entry == id and entry == name
  action release(j: int, written: bool): bool = {
    val c = call(j)
    val held = if (c.receipt > 0) st.pool.get(c.receipt) else missing
    val ours = matches(held, owner(j), c.receipt, c.receipt, c.id)
    all {
      Set("proved", "released").contains(c.phase), not(locked(slot(j))),
      st' = { ...st, pool: if (written and ours) st.pool.set(c.receipt, idle) else st.pool,
        calls: st.calls.set(j, { ...c, phase: if (ours and not(written)) "stranded" else "released" }),
        stale: st.stale or (c.phase == "released" and held.attempt > 0 and written) },
    }
  }
  action step = {
    nondet j = jobs.oneOf()
    any {
      reserve(j), lock(j), post(j), complete(j), save(j),
      record(j), handoff(j), abort(j), send(j), loseReply(j), refuse(j), progress(j),
      release(j, true), release(j, false),
      nondet i = ids.oneOf()
      any { validate(j, i, false), validate(j, i, true), change(j, i, "deleted"),
            change(j, i, "rotated"), change(j, i, "revoked"), reply(j, i) },
      nondet read = Set("terminal", "wrongJob", "wrongId", "wrongName", "pending", "unavailable").oneOf()
      observe(j, read),
      all { jobs.forall(a => Set("stranded", "released", "failed").contains(call(a).phase)), st' = st },
    }
  }

  val inv_keys = partition(1) == 1 and 2.to(11).forall(v => partition(v) == 2)
  val inv_lock = jobs.forall(k => jobs.filter(j => slot(j) == k and holds(j)).size() <= 1)
  val inv_pool = ids.forall(i => {
    val o = st.pool.get(i)
    o == missing or (o == idle and not(Set("none", "late", "pending").contains(st.remote.get(i))))
      or jobs.exists(j => o == owner(j) and call(j).id == i and home(i) == slot(j)
          and present(i) and call(j).phase != "released")
  })
  val inv_selection = jobs.forall(j => {
    val c = call(j)
    all {
      (st.remote.get(fresh(j)) != "none") implies not(mayReserve(j)),
      (c.phase == "post") implies (c.receipt == 0 and candidates(j).size() == 0),
      c.dropIds.forall(i => st.pool.get(i) == idle and not(present(i)) and home(i) == slot(j)),
      (c.phase == "save") implies (present(c.id) and home(c.id) == slot(j) and
        (if (c.id == fresh(j)) candidates(j).size() == 0 and st.pool.get(c.id) == missing
         else candidates(j).contains(c.id))),
    }
  })
  // A crash before publishing a receipt still pins the slot. Neither silence
  // nor a failed release is a timeout. No two borrowers may even be ready
  // to hand out the same credential, let alone have live containers.
  def pinned(j: int): bool = not(Set("wait", "reserved", "scan", "post", "save", "failed", "released").contains(call(j).phase))
  val inv_durable = jobs.forall(j => {
    val c = call(j)
    all {
      pinned(j) implies (c.id > 0 and st.pool.get(c.id) == owner(j)),
      (c.runner != "none" or Set("ready", "recorded").contains(c.phase)) implies
        (c.receipt == c.id and c.id > 0),
      (c.phase == "proved" or c.phase == "released") implies
        ((c.runner == "refused" and c.evidence == "nonstart") or
         (c.runner == "cleaned" and c.evidence == "terminal")),
    }
  })
  val inv_exclusive = not(pinned(1) and pinned(2) and call(1).id == call(2).id)
  // Distinguish stale evidence with just one mismatched field, including
  // a prior nonce for an otherwise identical attempt and registration.
  val inv_fence = jobs.forall(j => {
    val o = owner(j)
    all {
      not(matches(o, { ...o, nonce: 0 }, 1, 1, 1)),
      not(matches(o, { ...o, attempt: 3 - j }, 1, 1, 1)),
      not(matches(o, o, 1, 2, 1)), not(matches(o, o, 2, 1, 1)),
    }
  })
  val inv_safety = inv_keys and inv_lock and inv_pool and inv_selection and inv_durable and inv_exclusive and inv_fence

  val inv_unreached_stale = not(st.stale and jobs.exists(j => call(j).phase == "released"
    and call(j).evidence == "terminal" and call(3 - j).phase == "ready" and call(j).id == call(3 - j).id))
  val inv_unreached_crash = not(st.other == 1 and call(1).phase == "stranded" and call(1).receipt == 0
    and call(2).phase == "ready" and call(2).id == fresh(2))
  val inv_unreached_rotation = not(st.remote.get(1) == "deleted" and st.pool.get(1) == missing
    and call(1).phase == "ready" and call(1).id == fresh(1))
  val inv_unreached_late = not(st.remote.get(fresh(1)) == "late" and st.other == 1
    and call(2).phase == "ready" and call(2).id == fresh(2))

  action openPool(j: int): bool = reserve(j).then(lock(j))
  action create(j: int): bool = post(j).then(complete(j)).then(reply(j, fresh(j)))
  action deliver(j: int): bool = save(j).then(record(j)).then(handoff(j))
  action borrow(j: int, i: int): bool = openPool(j).then(validate(j, i, false)).then(deliver(j))
  action clean(j: int): bool = progress(j).then(progress(j)).then(progress(j))
  action settle(j: int): bool = send(j).then(clean(j)).then(observe(j, "terminal")).then(release(j, true))

  run sameKeyTest = begin(1, 1).then(openPool(1)).then(reserve(2)).then(validate(1, 1, false))
    .expect(locked(slot(2)) and inv_safety)
    .then(deliver(1)).then(send(1)).then(progress(1)).then(lock(2)).then(create(2)).then(deliver(2))
    .expect(call(1).runner == "running" and call(2).id == fresh(2) and inv_safety)

  run independentKeysTest = begin(7, 1).then(openPool(1)).then(openPool(2)).then(create(2))
    .expect(holds(1) and holds(2) and inv_safety)
    .then(validate(1, 1, false)).then(deliver(1)).then(deliver(2))
    .expect(call(1).id == 1 and call(2).id == fresh(2) and inv_safety)

  run staleSettlementTest = begin(1, 1).then(borrow(1, 1)).then(settle(1)).then(release(1, true))
    .then(borrow(2, 1)).then(release(1, true))
    .expect(not(inv_unreached_stale) and st.pool.get(1) == owner(2) and inv_safety)

  run refusalTest = begin(1, 0).then(openPool(1)).then(create(1)).then(deliver(1)).then(send(1))
    .then(refuse(1)).then(release(1, true)).then(borrow(2, fresh(1)))
    .expect(st.remote.get(fresh(2)) == "none" and call(2).id == fresh(1) and inv_safety)

  run crashBeforeReceiptTest = begin(1, 1).then(openPool(1)).then(validate(1, 1, false))
    .then(save(1)).then(abort(1)).then(openPool(2)).then(create(2)).then(deliver(2))
    .expect(not(inv_unreached_crash) and not(mayReserve(1)) and st.pool.get(1) == owner(1) and inv_safety)

  run failedReceiptSyncTest = begin(1, 1).then(openPool(1)).then(validate(1, 1, false))
    .then(save(1)).then(record(1)).then(abort(1))
    .expect(call(1).receipt == 1 and call(1).runner == "none" and st.pool.get(1) == owner(1) and inv_safety)

  run failedPoolWriteTest = begin(1, 1).then(openPool(1)).then(change(1, 1, "rotated"))
    .then(validate(1, 1, false)).then(create(1)).then(abort(1))
    .expect(st.pool.get(1) == idle and st.pool.get(fresh(1)) == missing and inv_safety)
    .then(openPool(2)).then(validate(2, 1, false)).then(create(2)).then(deliver(2))
    .expect(st.pool.get(1) == missing and call(2).id == fresh(2) and inv_safety)

  run lostRegistrationReplyTest = begin(1, 0).then(openPool(1)).then(post(1)).then(complete(1))
    .then(abort(1)).expect(not(mayReserve(1)) and st.remote.get(fresh(1)) == "active"
      and st.pool.get(fresh(1)) == missing and inv_safety)

  run delayedRegistrationTest = begin(1, 0).then(openPool(1)).then(post(1)).then(abort(1))
    .then(openPool(2)).then(create(2)).then(deliver(2)).then(complete(1))
    .expect(not(inv_unreached_late) and st.pool.get(fresh(1)) == missing and inv_safety)

  run deletedIdentityTest = begin(1, 1).then(openPool(1)).then(change(1, 1, "deleted"))
    .then(validate(1, 1, false)).then(create(1)).then(deliver(1))
    .expect(not(inv_unreached_rotation) and inv_safety)

  run busyThenReadyTest = begin(1, 2).then(openPool(1)).then(validate(1, 1, true))
    .then(validate(1, 2, false)).then(deliver(1)).then(borrow(2, 1))
    .expect(st.pool.get(1) == owner(2) and st.pool.get(2) == owner(1) and inv_safety)

  run failedValidationTest = begin(1, 2).then(openPool(1)).then(change(1, 1, "deleted"))
    .then(validate(1, 1, false)).then(abort(1))
    .expect(st.pool.get(1) == idle and st.remote.get(fresh(1)) == "none" and inv_safety)
    .then(openPool(2)).then(validate(2, 1, false)).then(validate(2, 2, false)).then(deliver(2))
    .expect(st.pool.get(1) == missing and call(2).id == 2 and inv_safety)

  run duplicateIdTest = begin(1, 1).then(borrow(1, 1)).then(openPool(2))
    .then(post(2)).then(complete(2)).then(reply(2, 1))
    .expect(call(2).phase == "failed" and st.pool.get(1) == owner(1) and inv_safety)

  run revokedCredentialTest = begin(1, 1).then(openPool(1)).then(change(1, 1, "revoked"))
    .then(validate(1, 1, false)).then(deliver(1)).then(send(1)).then(clean(1)).then(observe(1, "terminal"))
    .then(openPool(2)).then(create(2)).then(deliver(2))
    .expect(call(1).phase == "stranded" and st.pool.get(1) == owner(1) and call(2).id != 1 and inv_safety)

  run delayedStartTest = begin(1, 1).then(borrow(1, 1)).then(send(1)).then(loseReply(1))
    .then(openPool(2)).then(create(2)).then(deliver(2)).then(progress(1)).then(progress(1))
    .expect(call(1).runner == "ended" and st.pool.get(1) == owner(1) and inv_safety)
    .then(progress(1)).then(observe(1, "terminal")).then(release(1, true))
    .expect(st.pool.get(1) == idle and st.pool.get(fresh(2)) == owner(2) and inv_safety)

  run wrongClaimTest = begin(1, 1).then(borrow(1, 1)).then(send(1)).then(clean(1)).then(observe(1, "wrongId"))
    .expect(call(1).phase == "stranded" and st.pool.get(1) == owner(1) and inv_safety)

  run lostClaimTest = begin(1, 1).then(borrow(1, 1)).then(send(1)).then(clean(1)).then(observe(1, "unavailable"))
    .expect(call(1).phase == "stranded" and st.pool.get(1) == owner(1) and inv_safety)

  run failedReleaseTest = begin(1, 1).then(borrow(1, 1)).then(send(1)).then(clean(1))
    .then(observe(1, "terminal")).then(release(1, false)).then(openPool(2))
    .expect(candidates(2).size() == 0 and st.pool.get(1) == owner(1) and inv_safety)
}
