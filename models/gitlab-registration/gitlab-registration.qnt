// wrq-manager/src/forge/gitlab_registry.rs and gitlab_api.rs: two already
// admitted calls contend for an exclusive registration file lock or use distinct
// keys. A waiting call after an error/crash denotes a subsequent admission, not
// permission to retry a launched job. Done records successful returns for checks;
// it is NOT manager storage. Job launch, system IDs and settlement are separate.
//
// Check key separation, serialized lookup, intent before POST, no lost live
// registration, and publication only of durable, current credentials. Two fresh
// runner IDs total, up to three token generations per ID; unbounded restarts and
// errors within those bounds. A UUID is a fresh number within its key. Assume a
// trusted private directory, atomic replacement, unique descriptions, stable
// credentials and policy between the last check and handoff, and complete
// project listings after prior requests finish. Restarts are process crashes,
// not power loss. No fairness, filesystem corruption, token bytes or HTTP syntax.
// lateStep deliberately relaxes request quiescence: file locks cannot fence an
// earlier POST still executing at GitLab. Its duplicate is a witness, not a
// claim of exactly-once creation under arbitrary network failures.
module gitlab_registration {
  pure val jobs = Set(1, 2)
  pure val ids = Set(1, 2)
  pure val slots = Set(1, 2)

  // API values stand for endpoints after trimming trailing slashes. The tag
  // set represents sorting + deduplication, not a subset eligibility test.
  pure def key(example: int): { forge: str, api: int, project: int, tags: Set[str] } = {
    val tags = if (example == 1) ["x", "linux", "x"]
               else if (example == 5) ["linux"]
               else if (example == 6) ["Linux", "x"]
               else ["linux", "x"]
    { forge: if (example == 2) "other" else "main",
      api: if (example == 3) 2 else 1,
      project: if (example == 4) 2 else 1,
      tags: tags.indices().map(i => tags.nth(i)) }
  }
  pure def slotFor(example: int): int = if (key(example) == key(0)) 1 else 2

  type File = { description: int, id: int, token: int }
  type Runner = { owner: int, description: int, token: int, live: bool, valid: bool, policy: bool }
  type Call = { phase: str, id: int, token: int }
  type State = {
    other: int, calls: int -> Call, files: int -> File, remote: int -> Runner,
    created: int, recovered: bool, delayed: int, delayedDescription: int
  }
  var st: State
  pure val missing = { description: 0, id: 0, token: 0 }
  pure val absent = { owner: 0, description: 0, token: 0, live: false, valid: false, policy: false }
  pure val waiting = { phase: "wait", id: 0, token: 0 }
  pure def holds(c: Call): bool = c.phase != "wait" and c.phase != "done"
  def slot(j: int): int = if (j == 1) 1 else st.other
  def file(j: int): File = st.files.get(slot(j))
  def call(j: int): Call = st.calls.get(j)
  def runner(j: int): Runner = st.remote.get(call(j).id)
  def busy(k: int): bool = jobs.exists(j => slot(j) == k and holds(call(j)))
  def matches(k: int): Set[int] = ids.filter(i => {
    val r = st.remote.get(i)
    r.live and r.owner == k and r.description == st.files.get(k).description
  })
  action begin(example: int): bool = st' = {
    other: slotFor(example), calls: jobs.mapBy(_ => waiting), files: slots.mapBy(_ => missing),
    remote: Set(0, 1, 2).mapBy(_ => absent), created: 0, recovered: false,
    delayed: 0, delayedDescription: 0,
  }
  // One representative of each equivalence class; inv_keys checks the partition.
  action init = any { begin(1), begin(4) }
  action move(j: int, c: Call): bool = st' = { ...st, calls: st.calls.set(j, c) }
  action advance(j: int, phase: str): bool = move(j, { ...call(j), phase: phase })

  // gitlab_registry::acquire/lock/load: read only under the lock. A persisted
  // intent has a description but no ID. Model the entire load as one read.
  action acquire(j: int): bool = all {
    call(j).phase == "wait", not(busy(slot(j))),
    move(j, { phase: if (file(j).description == 0) "intent"
                     else if (file(j).id == 0) "list" else "get",
              id: file(j).id, token: file(j).token }),
  }
  // new_intent: no POST before save. Failure before rename takes failClosed
  // in 'intent'; an intent visible after failed sync takes it in 'create'.
  action saveIntent(j: int): bool = all {
    call(j).phase == "intent",
    st' = { ...st,
      files: st.files.set(slot(j), { ...missing, description: file(j).description + 1 }),
      calls: st.calls.set(j, { ...waiting, phase: "create" }),
    },
  }
  // gitlab_api::find_runner: GET all pages, refusing multiple exact matches.
  action reconcile(j: int): bool = {
    val found = matches(slot(j))
    all {
      call(j).phase == "list",
      if (found.size() == 0) advance(j, "create")
      else if (found.size() == 1)
        move(j, { phase: "get", id: if (found.contains(1)) 1 else 2, token: 0 })
      else move(j, waiting),
    }
  }
  // RunnerApi::check_scope: GET details checks exact description, project,
  // tags, locked, !paused and !run_untagged. A 404 replaces a ready entry,
  // but aborts reconciliation if the runner just disappeared after the list.
  action inspect(j: int): bool = {
    val r = runner(j)
    all {
      call(j).phase == "get",
      if (not(r.live) and file(j).id != 0) advance(j, "intent")
      else if (not(r.live) or not(r.policy) or r.owner != slot(j) or r.description != file(j).description)
        move(j, waiting)
      else advance(j, if (file(j).id == 0) "reset" else "verify"),
    }
  }
  // POST /runners/verify: revoked, expired and superseded tokens return 403.
  // Transport errors and unexpected responses instead take failClosed.
  action verify(j: int): bool = all {
    call(j).phase == "verify",
    advance(j, if (runner(j).valid and runner(j).token == call(j).token) "publish" else "reset"),
  }
  pure def registration(k: int, desc: int): Runner = {
    owner: k, description: desc, token: 1, live: true, valid: true, policy: true,
  }
  // POST /user/runners commits remotely. A dropped response can leave the
  // intent as the only local evidence. No new POST on a successful match.
  action create(j: int): bool = {
    val id = st.created + 1
    all {
      call(j).phase == "create", id <= 2,
      st' = { ...st, created: id,
        remote: st.remote.set(id, registration(slot(j), file(j).description)),
        calls: st.calls.set(j, { phase: "created", id: id, token: 1 }),
      },
    }
  }
  // RunnerApi::reset: even a 404 fails this call. Re-read on a new admission.
  action reset(j: int): bool = {
    val r = runner(j)
    all {
      call(j).phase == "reset",
      if (not(r.live)) move(j, waiting)
      else all {
        r.token < 3,
        st' = { ...st, recovered: st.recovered or file(j).id == 0,
          remote: st.remote.set(call(j).id, { ...r, valid: true, token: r.token + 1 }),
          calls: st.calls.set(j, { ...call(j), phase: "rotated", token: r.token + 1 }),
        },
      },
    }
  }
  // gitlab_registry::publish/save: ready-file rename then directory sync. Failure may leave
  // either file visible. Rollback targets only a newly created registration.
  action persist(j: int, renamed: bool, synced: bool): bool = {
    val c = call(j)
    val record = { description: file(j).description, id: c.id, token: c.token }
    all {
      c.phase == "created" or c.phase == "rotated", synced implies renamed,
      st' = { ...st,
        files: if (renamed) st.files.set(slot(j), record) else st.files,
        calls: st.calls.set(j, if (synced) { ...c, phase: "publish" }
                              else if (c.phase == "created") { ...c, phase: "undo" }
                              else waiting),
      },
    }
  }
  action rollback(j: int): bool = all {
    call(j).phase == "undo",
    st' = { ...st, calls: st.calls.set(j, waiting),
      remote: st.remote.set(call(j).id, { ...runner(j), live: false }) },
  }
  action publish(j: int): bool = all { call(j).phase == "publish", advance(j, "done") }

  // Includes failure before intent commit, incomplete list, detail/verify
  // errors, lost POST/reset replies and failed DELETE. No bootstrap returned.
  action failClosed(j: int): bool = all { holds(call(j)), move(j, waiting) }
  action restart = all {
    jobs.exists(j => holds(call(j))),
    st' = { ...st, calls: jobs.mapBy(j => if (holds(call(j))) waiting else call(j)) },
  }
  // Environment faults between uses. Also allow deletion between list and
  // GET, or after a 403, so inspection and reset can independently see 404.
  action change(i: int, reason: str): bool = {
    val r = st.remote.get(i)
    all {
      r.live,
      not(busy(r.owner)) or (reason == "delete" and
        jobs.exists(j => Set("get", "reset").contains(call(j).phase) and call(j).id == i)),
      st' = { ...st, remote: st.remote.set(i,
        if (reason == "delete") { ...r, live: false }
        else if (reason == "drift") { ...r, policy: false }
        else { ...r, valid: false }) },
    }
  }
  action step = {
    nondet j = jobs.oneOf()
    any {
      acquire(j), saveIntent(j), reconcile(j), inspect(j), verify(j), create(j), reset(j),
      persist(j, true, true), persist(j, false, false), persist(j, true, false),
      rollback(j), publish(j), failClosed(j), restart,
      change(j, "delete"), change(j, "revokeOrExpire"), change(j, "drift"),
      all { jobs.forall(a => call(a).phase == "done"), st' = st },
    }
  }

  val inv_keys = slotFor(1) == 1 and Set(2, 3, 4, 5, 6).forall(v => slotFor(v) == 2)
  val inv_lock = slots.forall(k => jobs.filter(j => slot(j) == k and holds(call(j))).size() <= 1)
  val inv_files = slots.forall(k => {
    val f = st.files.get(k)
    val r = st.remote.get(f.id)
    (f.id == 0 and f.token == 0) or
      (r.owner == k and r.description == f.description and f.token > 0 and f.token <= r.token)
  })
  // A stale ready file is legal after a failed reset or DELETE. An untracked
  // live runner, a second live runner, or replacing a good registration is not.
  val inv_tracked = ids.forall(i => {
    val r = st.remote.get(i)
    not(r.live) or slots.exists(k => r.owner == k and matches(k) == Set(i) and
      (st.files.get(k).id == 0 or st.files.get(k).id == i))
  })
  val inv_intent = jobs.forall(j => call(j).phase != "create" or
    (file(j).description > 0 and file(j).id == 0 and matches(slot(j)).size() == 0))
  val inv_reset_target = jobs.forall(j => {
    val r = runner(j)
    call(j).phase != "reset" or (r.owner == slot(j) and r.description == file(j).description and
      r.policy and (file(j).id == 0 or not(r.valid) or file(j).token != r.token))
  })
  val inv_publish = jobs.forall(j => {
    val c = call(j)
    val r = runner(j)
    c.phase != "publish" or (r.owner == slot(j) and r.live and r.valid and r.policy and
      c.id == file(j).id and c.token == file(j).token and c.token == r.token)
  })
  val inv_reuse = jobs.forall(j => {
    val c = call(j)
    val r = runner(j)
    c.phase != "done" or (r.owner == slot(j) and c.token > 0 and
      (not(r.live) or (file(j).id == c.id and file(j).token >= c.token)) and
      jobs.forall(a => call(a).phase != "undo" or call(a).id != c.id))
  })
  val inv_safety = inv_keys and inv_lock and inv_files and inv_tracked and inv_intent and
    inv_reset_target and inv_publish and inv_reuse

  // At least one successful reset from intent and two distinct admissions
  // returning the recovered credential, without another registration.
  val inv_unreached_recovered_reuse = not(st.recovered and st.created == 1 and
    jobs.forall(j => call(j).phase == "done" and call(j).token == 2))

  // Beyond the safety assumption: the first POST times out before committing.
  action timeoutInFlight(j: int): bool = all {
    call(j).phase == "create", st.delayed == 0, st.created == 0,
    st' = { ...st, calls: st.calls.set(j, waiting), delayed: slot(j),
            delayedDescription: file(j).description },
  }
  action completeLate = all {
    st.delayed != 0, st.created < 2,
    st' = { ...st, created: st.created + 1, delayed: 0,
      remote: st.remote.set(st.created + 1, registration(st.delayed, st.delayedDescription)) },
  }
  action lateStep = any { step, timeoutInFlight(1), completeLate }
  val inv_unreached_late_duplicate = not(slots.exists(k => matches(k).size() > 1))

  action firstCreate(j: int): bool = acquire(j).then(saveIntent(j)).then(create(j))
  action commit(j: int): bool = persist(j, true, true).then(publish(j))
  action checkReady(j: int): bool = acquire(j).then(inspect(j)).then(verify(j))
  action recover(j: int): bool = acquire(j).then(reconcile(j)).then(inspect(j)).then(reset(j))

  run concurrentSameKeyTest = begin(1).then(firstCreate(1))
    .expect(busy(slot(2)) and call(2) == waiting and inv_safety)
    .then(commit(1)).then(checkReady(2)).then(publish(2))
    .expect(st.created == 1 and call(1) == call(2) and inv_safety)

  run independentKeysTest = begin(4).then(acquire(1)).then(firstCreate(2))
    .expect(holds(call(1)) and holds(call(2)) and inv_safety)
    .then(saveIntent(1)).then(create(1)).then(commit(2)).then(commit(1))
    .expect(call(1).id != call(2).id and inv_safety)

  run lostCreateReplyTest = begin(1).then(firstCreate(1)).then(failClosed(1))
    .then(recover(2)).then(commit(2)).then(checkReady(1)).then(publish(1))
    .expect(not(inv_unreached_recovered_reuse) and inv_safety)

  run restartBeforeAndAfterSaveTest = begin(1).then(firstCreate(1)).then(restart)
    .then(recover(2)).then(persist(2, true, true)).then(restart)
    .then(checkReady(1)).then(publish(1))
    .expect(st.created == 1 and call(1).token == 2 and inv_safety)

  run lostResetReplyTest = begin(1).then(firstCreate(1)).then(commit(1))
    .then(change(1, "revokeOrExpire")).then(checkReady(2)).then(reset(2)).then(failClosed(2))
    .expect(file(2).token == 1 and st.remote.get(1).token == 2 and inv_safety)
    .then(checkReady(2)).then(reset(2)).then(commit(2))
    .expect(st.created == 1 and call(2).token == 3 and inv_safety)

  run failedIntentWriteTest = begin(1).then(acquire(1)).then(failClosed(1))
    .expect(st.created == 0 and file(1) == missing and inv_safety)
    .then(acquire(2)).then(saveIntent(2)).then(restart)
    .then(acquire(1)).then(reconcile(1)).then(create(1)).then(commit(1))
    .expect(st.created == 1 and inv_safety)

  run rollbackRefusedTest = begin(1).then(firstCreate(1)).then(persist(1, false, false))
    .then(failClosed(1)).then(recover(2)).then(commit(2))
    .expect(st.created == 1 and call(2).token == 2 and inv_safety)

  run directorySyncFailedTest = begin(1).then(firstCreate(1)).then(persist(1, true, false))
    .then(rollback(1)).expect(file(1).id == 1 and not(st.remote.get(1).live) and inv_safety)
    .then(acquire(2)).then(inspect(2)).then(saveIntent(2)).then(create(2)).then(commit(2))
    .expect(call(2).id == 2 and file(2).description == 2 and inv_safety)

  run resetSaveFailedTest = begin(1).then(firstCreate(1)).then(commit(1))
    .then(change(1, "revokeOrExpire")).then(checkReady(2)).then(reset(2))
    .then(persist(2, false, false)).expect(call(2) == waiting and file(2).token == 1 and inv_safety)
    .then(checkReady(2)).then(reset(2)).then(commit(2))
    .expect(st.created == 1 and call(2).token == 3 and inv_safety)

  run deletedDuringResetTest = begin(1).then(firstCreate(1)).then(commit(1))
    .then(change(1, "revokeOrExpire")).then(checkReady(2)).then(change(1, "delete"))
    .then(reset(2)).expect(call(2) == waiting and file(2).id == 1 and inv_safety)
    .then(acquire(2)).then(inspect(2)).then(saveIntent(2)).then(create(2)).then(commit(2))
    .expect(call(1).id != call(2).id and inv_safety)

  run intentTargetDisappearedTest = begin(1).then(firstCreate(1)).then(restart)
    .then(acquire(2)).then(reconcile(2)).then(change(1, "delete")).then(inspect(2))
    .expect(call(2) == waiting and file(2).id == 0 and st.created == 1 and inv_safety)
    .then(acquire(1)).then(reconcile(1)).then(create(1)).then(commit(1))
    .expect(call(1).id == 2 and file(1).description == 1 and inv_safety)

  run verifyUnavailableTest = begin(1).then(firstCreate(1)).then(commit(1))
    .then(acquire(2)).then(inspect(2)).then(failClosed(2))
    .expect(call(2) == waiting and file(2).token == 1 and inv_safety)
    .then(checkReady(2)).then(publish(2))
    .expect(call(1) == call(2) and st.created == 1 and inv_safety)

  run driftRefusedTest = begin(1).then(firstCreate(1)).then(commit(1))
    .then(change(1, "drift")).then(acquire(2)).then(inspect(2))
    .expect(call(2) == waiting and st.created == 1 and file(2).token == 1 and inv_safety)

  run latePostAmbiguousTest = begin(1).then(acquire(1)).then(saveIntent(1))
    .then(timeoutInFlight(1)).then(acquire(2)).then(reconcile(2)).then(create(2))
    .then(completeLate).then(restart).then(acquire(1)).then(reconcile(1))
    .expect(not(inv_unreached_late_duplicate) and call(1) == waiting and file(1).id == 0)
}
