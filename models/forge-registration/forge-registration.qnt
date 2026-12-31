// Manager-owned CI launch and settlement (wrq-manager/src). One queued job,
// one durable admission, one execution clone, one start RPC and one rival
// claimant. Two fitting hosts; busy and incompatible hosts cannot be selected.
// A manager crash can lose a prepared credential or a reply, not a sent RPC.
// The runner and the forge can make progress independently of the manager.
// Checks admission before preparation, host eligibility, private delivery,
// at-most-one launch and task, exact terminal conclusions, safe deletion and
// release only on proven non-start or verified completion after cleanup.
//
// One cached candidate in the exact pool key, plus one possible new identity.
// The lease model covers competing acquisitions and generation fencing. Here
// the private registry and claim receipt survive process restart. A credential
// is a kind, not bytes. Runner settings are NOT the manager's API token or a
// registration token. Assume trusted runner images honoring one-job execution,
// authenticated delivery and stable terminal conclusions. GitLab alone permits
// another process on the same ID. One read summarizes bounded retries. No poll
// policy, sizing, engine internals, eventual cleanup or progress guarantee.
module forge_registration {
  pure val modes = Set("github", "githubReuse", "gitlab", "gitea", "giteaReuse", "inline", "named")
  pure val hosts = Set("settings", "remote", "busy", "incompatible")
  // Fresh registration 71, rival 72, validated cached 73. Process 1 is our
  // GitLab system ID, fresh GitHub name or Forgejo project; 3 is the cached
  // GitHub/Gitea name. These track provenance, not necessarily RPC fields.
  // ledger abstracts the durable job together with its private claim receipt.
  type Launch = { registration: int, process: int, bootstrap: str, leasedBootstrap: str, apiPath: bool }
  pure val empty = { registration: 0, process: 0, bootstrap: "none", leasedBootstrap: "none", apiPath: false }
  pure def publicPart(x: Launch): Launch = { ...x, bootstrap: "none", leasedBootstrap: "none" }
  pure def forRunner(x: Launch): Launch = { ...x, apiPath: false }
  pure def credential(mode: str): str =
    if (mode == "githubReuse") "actionsSettings" else if (mode == "giteaReuse") "persistentRunnerFile"
    else if (mode == "github") "jit" else if (mode == "gitlab") "projectToken"
    else if (mode == "gitea") "ephemeralRunnerFile"
    else if (mode == "inline") "snapshotBytes" else "namedReference"
  type State = {
    mode: str, localFile: bool, phase: str, selected: str, grant: str,
    ledger: Launch, execution: Launch, wire: Launch, runnerRecord: Launch,
    diagnostic: Launch, reserved: bool, checked: bool, preparations: int, lease: str,
    runner: str, starts: int, privateFile: str, polling: bool, tasks: int,
    claimant: str, evidence: str, deleteRequest: int, idleMatch: bool,
  }
  var st: State
  pure def queued(mode: str, localFile: bool): State = {
    mode: mode, localFile: localFile, phase: "queued", selected: "none", grant: "none",
    ledger: { ...empty, apiPath: not(Set("inline", "named").contains(mode)) },
    execution: empty, wire: empty, runnerRecord: empty,
    diagnostic: empty, reserved: false, checked: false, preparations: 0, lease: "none",
    runner: "idle", starts: 0, privateFile: "none", polling: false, tasks: 0,
    claimant: "none", evidence: "none", deleteRequest: 0, idleMatch: false,
  }
  action init = {
    nondet mode = modes.oneOf()
    nondet hasPath = Set(true, false).oneOf()
    st' = queued(mode, hasPath)
  }
  val forgejo = Set("inline", "named").contains(st.mode)
  val github = Set("github", "githubReuse").contains(st.mode)
  val gitea = Set("gitea", "giteaReuse").contains(st.mode)
  val persistent = Set("githubReuse", "giteaReuse").contains(st.mode)
  val gitlab = st.mode == "gitlab"
  val active = not(Set("down", "failed", "passed", "workflowFailed", "cancelled", "unconfirmed").contains(st.phase))
  val expectedId = if (st.checked) 73 else 71
  val expectedProcess = if (st.checked) 3 else 1

  // forge/forgejo_ci/intake.rs:302 and cluster/pool_service/admission.rs:13.
  // A local CA path or other non-portable mount still pins; API access does not.
  def eligible(host: str): bool = Set("settings", "remote").contains(host)
    and (not(st.localFile) or host == "settings")
  action probe(host) = all {
    st.phase == "queued", eligible(host),
    st' = { ...st, phase: "probe", selected: host, diagnostic: forRunner(st.ledger) },
  }
  action selectHost = all {
    st.phase == "probe",
    st' = { ...st, phase: "selected" },
  }
  // pool_service/admission.rs:313-413: a failed save never starts a call.
  action commitGrant = all {
    st.phase == "selected",
    st' = { ...st, phase: "admitted", grant: st.selected },
  }
  // forge/bootstrap.rs:12-28 and gitea_launch.rs:659. The manager rechecks
  // Gitea head, repository, run, labels and demand before reserving a POST.
  // Exclusive file creation survives even a lost registration reply.
  val mayReserve = st.phase == "admitted" and not(st.reserved)
    and (github or (gitea and st.claimant == "none"))
  action reserve = all {
    mayReserve,
    st' = { ...st, phase: if (persistent) "lookup" else "registering", reserved: true },
  }
  // forge/registration.rs:102-153, github_api.rs:424 and gitea_launch.rs:320.
  // A scoped GET
  // checks ID, stable name, labels, persistence and idle status. With just one
  // candidate, skipping Busy or retiring stale both lead to a fresh POST.
  // Transport/authorization ambiguity instead aborts admission's preparation.
  pure val checks = Set("empty", "idle", "busy", "retired", "unavailable",
    "wrongId", "wrongName", "wrongScope", "wrongLabels", "ephemeral")
  pure def reusable(read: str): bool = all {
    not(Set("empty", "retired", "unavailable").contains(read)),
    read != "wrongId", read != "wrongName", read != "wrongScope",
    read != "wrongLabels", read != "ephemeral", read != "busy",
  }
  action lookup(read) = {
    // A conflicting API ID is not a confirmed retirement. GitHub also
    // refuses a name mismatch. Gitea rechecks the head before handoff.
    val abort = Set("unavailable", "wrongId").contains(read) or
      (github and read == "wrongName") or (gitea and st.claimant != "none")
    all {
      st.phase == "lookup",
      st' = { ...st, checked: read == "idle" and not(abort),
        phase: if (abort) "failed" else if (reusable(read)) "cached" else "registering" },
    }
  }
  action lostPostReply = all {
    st.phase == "registering",
    st' = { ...st, phase: "failed", preparations: st.preparations + 1 },
  }
  // forge/{github,gitlab,gitea}_launch.rs::prepare and forgejo_job.rs:490.
  // For a persistent identity the private busy record precedes the attempt
  // receipt. A crash in this gap cannot return it to the idle pool.
  val canPrepare = Set("registering", "cached").contains(st.phase) or
    (st.phase == "admitted" and (gitlab or forgejo))
  action prepare = all {
    canPrepare,
    st' = { ...st, phase: "prepared", preparations: st.preparations + 1,
      lease: if (persistent) "held" else "none",
      execution: { ...st.ledger, registration: if (forgejo) 0 else if (st.phase == "cached") 73 else 71,
        process: if (st.mode == "gitea") 0 else if (st.phase == "cached") 3 else 1, bootstrap: credential(st.mode) } },
  }
  // Includes failed preflight and an API error with no usable response.
  action preparationFailed = all {
    st.phase == "admitted",
    st' = { ...st, phase: "failed" },
  }
  action saveIdentity = all {
    st.phase == "prepared",
    st' = { ...st, phase: "ready", ledger: publicPart(st.execution) },
  }
  // Gitea exchanges the registration token on the manager. A DELETE also
  // needs a fresh matching idle ephemeral registration, not just its ID.
  action nonStart(id, idleMatch) = all {
    idleMatch implies st.mode == "gitea",
    st' = { ...st, phase: "failed", execution: empty, idleMatch: idleMatch,
      // bootstrap::failed_start runs on a definitive refusal of the direct
      // start call. Recovery cannot infer that proof from a missing attempt.
      lease: if (persistent and st.phase == "pending" and st.runner == "refused") "nonStart" else st.lease,
      deleteRequest: if (st.mode == "github" or idleMatch) id else 0 },
  }
  action saveFailed(idleMatch) = all {
    st.phase == "prepared", not(forgejo),
    nonStart(st.execution.registration, idleMatch),
  }
  // pool_service/admission.rs:449-500: move only the execution clone to the
  // bound runner. Debug output and the durable attempt use public fields.
  action send = {
    val request = forRunner(st.execution)
    all {
      st.phase == "ready",
      st' = { ...st, phase: "pending", execution: empty, diagnostic: publicPart(request),
        wire: if (persistent) { ...request, bootstrap: "none", leasedBootstrap: request.bootstrap } else request },
    }
  }
  val inFlight = st.wire != empty
  // forge/bootstrap.rs:76-95. Old receivers ignore leasedBootstrap;
  // they cannot pass a long-lived credential to a daemon without one-job mode.
  val legacyCanStart = inFlight and st.wire.bootstrap != "none"
  val delivered = if (persistent) st.wire.leasedBootstrap else st.wire.bootstrap
  action accept = all {
    inFlight, st.runner == "idle", delivered == credential(st.mode),
    st' = { ...st, runner: "running", starts: st.starts + 1, privateFile: delivered,
      runnerRecord: publicPart(st.wire), wire: empty },
  }
  action refuse = all {
    inFlight, st.runner == "idle",
    st' = { ...st, runner: "refused", wire: empty },
  }
  action lostReply = all {
    st.phase == "pending", not(inFlight),
    st' = { ...st, phase: "uncertain" },
  }
  // No replay of credential preparation or start on recovery. A delayed
  // request can be accepted while the manager is down or after it returns.
  action crash = all {
    active,
    st' = { ...st, phase: "down", selected: "none", execution: empty, evidence: "none" },
  }
  action restart = all {
    st.phase == "down",
    st' = { ...st, phase: if (st.grant == "none") "queued" else "uncertain" },
  }
  // pool_service/observation.rs:183-245. Only a definitive refusal or
  // fenced non-start is proof, never the loss of a reply. DELETE is an
  // attempt, not a guarantee of success. Unknown remote IDs may be orphaned.
  val observing = Set("pending", "uncertain", "observed").contains(st.phase)
  action proveNonStart(idleMatch) = all {
    observing, not(inFlight), Set("idle", "refused").contains(st.runner),
    nonStart(st.ledger.registration, idleMatch),
  }
  action observe = all {
    observing, st.starts == 1,
    st' = { ...st, phase: if (st.runner == "clean") "checking" else "observed" },
  }

  // github_launch::start / gitea_launch::start_daemon: a fresh one-job
  // process, even on a cached ID. A racing poll can have been matched before
  // exit but only become visible after cleanup, restart or the final API read.
  action poll = all {
    persistent, st.runner == "running", st.tasks == 0, not(st.polling),
    st' = { ...st, polling: true },
  }
  val canTake = st.tasks == 0 and (st.runner == "running" or st.polling)
  // The sibling has a different system ID but the same GitLab runner ID.
  action claim(who) = all {
    st.claimant == "none", st.evidence == "none" or (persistent and st.phase == "unconfirmed"),
    if (who == "ours") canTake else (who == "other" or (who == "sibling" and gitlab)),
    st' = { ...st, claimant: who, tasks: if (who == "ours") st.tasks + 1 else st.tasks,
      polling: who != "ours" and st.polling },
  }
  // A compatible different job can win the single poll. The queued job
  // can still be claimed by a rival, never by this spent process.
  action takeOtherJob = all {
    persistent, canTake,
    st' = { ...st, tasks: st.tasks + 1, polling: false },
  }
  action exit = all { st.runner == "running", st' = { ...st, runner: "exited" } }
  action clean = all {
    st.runner == "exited",
    st' = { ...st, runner: "clean", privateFile: "none" },
  }

  // forge/*_launch.rs::read_outcome and forgejo_conclusion.rs:68-104.
  // Job 1 is the queued job (logged task for Forgejo); 2 is a wrong result.
  // A foreign GitHub registration can reuse the expected runner name.
  // Full evidence without a claim means every GitHub read found this job
  // queued with neither ID nor name. Only JIT can then request deletion.
  pure val terminal = Set("full", "failure", "cancelled")
  pure def result(read: str): str =
    if (read == "failure") "workflowFailed" else if (read == "cancelled") "cancelled" else "passed"
  def confirms(read: str): bool = {
    val receipt = if (read == "unreadable") empty else st.ledger
    val job = if (read == "wrongJob") 2 else 1
    val registration = if (read == "missingId") 0 else if (st.claimant == "other") 72 else expectedId
    val process = if (read == "missingProcess") 0 else if (read == "wrongProcess"
      or st.claimant == "sibling" or (forgejo and st.claimant == "other")) 2 else expectedProcess
    all {
      st.claimant != "none", read != "unavailable", read != "pending", read != "unknownConclusion", job == 1,
      forgejo or (receipt.registration != 0 and registration == receipt.registration),
      st.mode == "gitea" or (receipt.process != 0 and process == receipt.process),
      st.mode != "giteaReuse" or read != "wrongRun",
    }
  }
  action settle(read) = all {
    st.phase == "checking",
    not(forgejo and Set("missingId", "unreadable").contains(read)),
    not(st.mode == "gitea" and Set("missingProcess", "wrongProcess").contains(read)),
    read == "wrongRun" implies st.mode == "giteaReuse",
    // On recovery an already recognized terminal result is immutable, but
    // its next read may still fail. The release reason survives that failure.
    (terminal.contains(st.lease) and terminal.contains(read)) implies read == st.lease,
    st' = { ...st, phase: if (not(confirms(read))) "unconfirmed"
        else if (persistent) "verified" else result(read), evidence: read,
      deleteRequest: if (st.mode == "github" and read == "full" and st.claimant == "none")
        st.ledger.registration else 0 },
  }
  // read_outcome runs before the manager saves the result. The lease records
  // the justification for release as a history variable, not a stored result.
  // A second release after recovery is idempotent.
  action release = all {
    st.phase == "verified",
    st' = { ...st, phase: "released", lease: st.evidence },
  }
  action finish = all {
    st.phase == "released",
    st' = { ...st, phase: result(st.evidence) },
  }
  action step = any {
    nondet h = hosts.oneOf()
    probe(h),
    selectHost, commitGrant, reserve,
    nondet check = checks.oneOf()
    lookup(check),
    lostPostReply, prepare, preparationFailed,
    saveIdentity, saveFailed(false), saveFailed(true),
    send, accept, refuse, lostReply, crash, restart, proveNonStart(false), proveNonStart(true), observe,
    poll, claim("ours"), claim("other"), claim("sibling"), takeOtherJob, exit, clean,
    nondet read = Set("full", "failure", "cancelled", "unknownConclusion", "unavailable",
      "unreadable", "pending", "wrongJob", "wrongRun", "missingId", "wrongProcess", "missingProcess").oneOf()
    settle(read),
    release, finish,
    all { not(active), st.phase != "down", st' = st },
  }

  val inv_admission = all {
    st.grant == "none" implies (not(st.reserved) and st.preparations == 0 and forRunner(st.ledger) == empty),
    (st.preparations > 0 and (github or gitea)) implies st.reserved,
    st.reserved implies not(mayReserve),
    st.grant != "none" implies (st.grant == "settings" or (st.grant == "remote" and not(st.localFile))),
    st.preparations <= 1, st.starts <= st.preparations,
    (inFlight or st.starts > 0) implies (st.grant != "none" and st.preparations == 1),
  }
  val inv_private = all {
    publicPart(st.ledger) == st.ledger, publicPart(st.runnerRecord) == st.runnerRecord,
    publicPart(st.diagnostic) == st.diagnostic,
    not(st.wire.apiPath or st.runnerRecord.apiPath or st.diagnostic.apiPath),
    (st.execution != empty) == Set("prepared", "ready").contains(st.phase),
    inFlight implies all {
      st.execution == empty, st.runner == "idle", publicPart(st.wire) == forRunner(st.ledger),
      Set("pending", "uncertain", "down").contains(st.phase),
      if (persistent) (not(legacyCanStart) and Set("actionsSettings", "persistentRunnerFile").contains(delivered))
      else (st.wire.leasedBootstrap == "none" and
        Set("jit", "projectToken", "ephemeralRunnerFile", "snapshotBytes", "namedReference").contains(delivered)),
    },
    st.starts > 0 implies (st.runnerRecord == forRunner(st.ledger) and not(inFlight)),
    st.privateFile == (if (Set("running", "exited").contains(st.runner)) credential(st.mode) else "none"),
  }
  val inv_cleanup = all {
    st.deleteRequest != 0 implies all {
      st.mode == "github" or (st.mode == "gitea" and st.idleMatch and st.starts == 0),
      st.deleteRequest == 71, not(inFlight),
      (st.phase == "failed" and st.starts == 0) or
        (st.runner == "clean" and st.claimant == "none" and st.evidence == "full"),
    },
    (st.mode == "github" and st.phase == "failed" and st.ledger.registration != 0) implies
      st.deleteRequest == st.ledger.registration,
    st.phase == "failed" implies (st.starts == 0 and not(inFlight)),
  }
  val inv_oneJob = all {
    st.tasks <= st.starts, st.tasks > 0 implies not(canTake),
    st.polling implies (persistent and st.starts == 1 and st.tasks == 0),
    st.claimant == "ours" implies st.tasks == 1,
  }
  val exact = all {
    st.runner == "clean", st.claimant == "ours",
    forgejo or st.ledger.registration == expectedId,
    st.mode == "gitea" or st.ledger.process == expectedProcess,
  }
  val inv_lease = all {
    st.checked implies (persistent and st.reserved),
    (st.phase == "cached") implies st.checked,
    st.phase == "registering" implies not(st.checked),
    st.lease != "none" implies (persistent and st.preparations == 1),
    (persistent and st.ledger.registration != 0) implies all {
      st.ledger.registration == expectedId, st.ledger.process == expectedProcess,
      Set("held", "nonStart").contains(st.lease) or terminal.contains(st.lease),
    },
    st.lease == "nonStart" implies (st.phase == "failed" and st.runner == "refused" and st.starts == 0),
    terminal.contains(st.lease) implies exact,
    (persistent and (inFlight or (st.starts > 0 and not(exact)))) implies st.lease == "held",
  }
  val inv_settlement = all {
    st.evidence != "none" implies (st.runner == "clean" and st.starts == 1),
    Set("verified", "released").contains(st.phase) implies
      (persistent and exact and terminal.contains(st.evidence)),
    Set("passed", "workflowFailed", "cancelled").contains(st.phase) implies all {
      exact, terminal.contains(st.evidence), st.phase == result(st.evidence),
      persistent implies st.lease == st.evidence,
    },
  }
  val inv_safety = inv_admission and inv_private and inv_cleanup and inv_oneJob and inv_lease and inv_settlement

  run probeOnlyTest = (st' = queued("github", false))
    .then(probe("remote")).then(selectHost).expect(not(canPrepare) and st.preparations == 0)
    .then(crash).then(restart).expect(st.phase == "queued" and st.grant == "none" and inv_safety)
  run localFilesTest = (st' = queued("gitlab", true))
    .expect(not(eligible("remote")) and not(eligible("busy")) and not(eligible("incompatible")))
    .then(probe("settings")).then(selectHost).then(commitGrant).then(prepare).then(saveFailed(false))
    .expect(st.phase == "failed" and st.deleteRequest == 0 and inv_safety)
  run lostPreparationTest = (st' = queued("github", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(crash).then(restart)
    .expect(st.execution == empty and not(canPrepare) and st.ledger.registration == 0 and st.reserved)
    .then(proveNonStart(false)).expect(st.deleteRequest == 0 and st.starts == 0 and inv_safety)
  run githubPostLostTest = (st' = queued("github", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(lostPostReply)
    .expect(st.reserved and not(mayReserve) and st.starts == 0 and st.deleteRequest == 0 and inv_safety)
  run githubRefusalTest = (st' = queued("github", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(saveIdentity)
    .then(send).then(refuse).then(proveNonStart(false))
    .expect(st.deleteRequest == 71 and st.starts == 0 and inv_safety)
  run githubLostReplyTest = (st' = queued("github", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(saveIdentity)
    .then(send).then(accept).then(lostReply).expect(st.deleteRequest == 0 and not(canPrepare))
    .then(crash).then(claim("ours")).then(exit).then(clean).then(restart).then(observe).then(settle("full"))
    .expect(st.phase == "passed" and st.deleteRequest == 0 and inv_safety)
  run githubUnclaimedTest = (st' = queued("github", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(saveIdentity)
    .then(send).then(accept).then(exit).then(clean).then(observe).then(settle("full"))
    .expect(st.phase == "unconfirmed" and st.deleteRequest == 71 and inv_safety)
  run githubClaimRaceTest = (st' = queued("github", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(saveIdentity)
    .then(send).then(claim("other")).then(accept).then(exit).then(clean).then(observe).then(settle("full"))
    .expect(st.phase == "unconfirmed" and st.deleteRequest == 0 and inv_safety)
  run githubWrongNameTest = (st' = queued("github", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(saveIdentity)
    .then(send).then(accept).then(claim("ours")).then(exit).then(clean).then(observe).then(settle("wrongProcess"))
    .expect(st.phase == "unconfirmed" and st.deleteRequest == 0 and inv_safety)
  run gitlabSharedIdTest = (st' = queued("gitlab", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(prepare).then(saveIdentity)
    .then(send).then(accept).then(claim("sibling")).then(exit).then(clean).then(observe).then(settle("full"))
    .expect(st.ledger.registration == 71 and st.phase == "unconfirmed" and st.deleteRequest == 0 and inv_safety)
  run gitlabRecoveryTest = (st' = queued("gitlab", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(prepare).then(saveIdentity)
    .then(send).then(crash).then(restart).expect(inFlight and not(canPrepare))
    .then(accept).then(observe).then(claim("ours")).then(exit).then(clean).then(observe).then(settle("full"))
    .expect(st.phase == "passed" and st.preparations == 1 and st.starts == 1 and inv_safety)
  run giteaChangedHeadTest = (st' = queued("gitea", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(claim("other"))
    .expect(not(mayReserve)).then(preparationFailed).expect(st.preparations == 0 and inv_safety)
  run giteaRefusalTest = (st' = queued("gitea", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(saveIdentity)
    .then(send).then(refuse).then(proveNonStart(true))
    .expect(st.idleMatch and st.deleteRequest == 71 and inv_safety)
  run giteaConflictTest = (st' = queued("gitea", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(saveIdentity)
    .then(claim("other")).then(send).then(accept).then(exit).then(clean).then(observe).then(settle("full"))
    .expect(st.phase == "unconfirmed" and st.deleteRequest == 0 and inv_safety)
  run giteaMissingReceiptTest = (st' = queued("gitea", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(saveIdentity)
    .then(send).then(accept).then(claim("ours")).then(exit).then(clean).then(observe).then(settle("unreadable"))
    .expect(st.phase == "unconfirmed" and st.deleteRequest == 0 and inv_safety)
  run giteaEphemeralTest = (st' = queued("gitea", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve).then(prepare).then(saveIdentity)
    .then(send).expect(st.wire.bootstrap == "ephemeralRunnerFile" and st.ledger.bootstrap == "none")
    .then(accept).then(claim("ours")).then(crash).then(exit).then(clean).then(restart).then(observe).then(settle("full"))
    .expect(st.phase == "passed" and st.ledger.registration == 71 and inv_safety)
  action admittedReuse(mode) = (st' = queued(mode, false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(reserve)
  action readyReuse(mode, read) = admittedReuse(mode).then(lookup(read)).then(prepare).then(saveIdentity)
  action runningReuse(mode) = readyReuse(mode, "idle").then(send).then(accept)
  action endedReuse(mode) = runningReuse(mode).then(claim("ours")).then(exit).then(clean).then(observe)

  run githubNewPersistentTest = readyReuse("githubReuse", "empty")
    .then(send).expect(not(legacyCanStart) and delivered == "actionsSettings" and inv_safety)
    .then(accept).then(claim("ours")).then(exit).then(observe)
    .expect(st.phase == "observed" and st.lease == "held" and inv_safety)
    .then(clean).then(observe).then(settle("full")).then(release).then(finish)
    .expect(st.phase == "passed" and st.ledger.registration == 71 and st.deleteRequest == 0 and inv_safety)
  run githubCachedFailureTest = endedReuse("githubReuse")
    .expect(st.ledger.registration == 73 and st.ledger.process == 3 and st.privateFile == "none")
    .then(settle("failure")).then(release).then(crash).then(restart).then(observe)
    .then(settle("failure")).then(release).then(finish)
    .expect(st.phase == "workflowFailed" and st.lease == "failure" and st.starts == 1 and inv_safety)
  run githubCachedWrongNameTest = endedReuse("githubReuse").then(settle("wrongProcess"))
    .expect(st.phase == "unconfirmed" and st.lease == "held" and inv_safety)
  run githubPersistentLateClaimTest = runningReuse("githubReuse").then(poll)
    .then(exit).then(clean).then(observe).then(settle("full"))
    .expect(st.phase == "unconfirmed" and st.lease == "held" and st.deleteRequest == 0)
    .then(claim("ours")).expect(st.lease == "held" and st.tasks == 1 and inv_safety)
  run githubLegacyRefusalTest = readyReuse("githubReuse", "idle").then(send)
    .expect(not(legacyCanStart)).then(refuse).then(proveNonStart(false))
    .expect(st.lease == "nonStart" and st.deleteRequest == 0 and inv_safety)
  run githubLookupFailureTest = admittedReuse("githubReuse").then(lookup("unavailable"))
    .expect(st.phase == "failed" and not(canPrepare) and st.preparations == 0 and inv_safety)
  run giteaRetiredTest = readyReuse("giteaReuse", "retired").then(send)
    .expect(st.ledger.registration == 71 and not(legacyCanStart) and delivered == "persistentRunnerFile")
    .then(accept).then(claim("ours")).then(exit).then(clean).then(observe)
    .then(settle("cancelled")).then(release).then(finish)
    .expect(st.phase == "cancelled" and st.deleteRequest == 0 and inv_safety)
  run giteaBusyTest = readyReuse("giteaReuse", "busy").then(send).then(refuse).then(lostReply)
    .then(crash).then(restart).then(proveNonStart(false))
    .expect(st.ledger.registration == 71 and st.lease == "held" and st.deleteRequest == 0 and inv_safety)
  run giteaCachedRecoveryTest = readyReuse("giteaReuse", "idle").then(send).then(crash).then(restart)
    .expect(inFlight and st.lease == "held" and not(canPrepare))
    .then(accept).then(poll).then(exit).then(clean).then(observe).then(claim("ours"))
    .then(settle("full")).then(release).then(finish)
    .expect(st.phase == "passed" and st.ledger.registration == 73 and st.tasks == 1 and inv_safety)
  run giteaCachedWrongJobTest = endedReuse("giteaReuse").then(settle("wrongJob"))
    .expect(st.phase == "unconfirmed" and st.lease == "held" and inv_safety)
  run giteaCachedWrongRunTest = endedReuse("giteaReuse").then(settle("wrongRun"))
    .expect(st.phase == "unconfirmed" and st.lease == "held" and inv_safety)
  run giteaCachedWrongNameTest = endedReuse("giteaReuse").then(settle("wrongProcess"))
    .expect(st.phase == "unconfirmed" and st.lease == "held" and inv_safety)
  run giteaCachedChangedHeadTest = admittedReuse("giteaReuse").then(claim("other")).then(lookup("idle"))
    .expect(st.phase == "failed" and st.preparations == 0 and inv_safety)
  run giteaCachedRivalTest = runningReuse("giteaReuse").then(takeOtherJob)
    .expect(not(canTake)).then(claim("other")).then(exit).then(clean).then(observe).then(settle("full"))
    .expect(st.phase == "unconfirmed" and st.lease == "held" and st.tasks == 1 and inv_safety)
  run giteaLostReceiptTest = admittedReuse("giteaReuse").then(lookup("idle")).then(prepare)
    .then(crash).then(restart).then(proveNonStart(false))
    .expect(st.lease == "held" and st.ledger.registration == 0 and st.starts == 0 and inv_safety)
  run giteaVerificationCrashTest = endedReuse("giteaReuse").then(settle("full"))
    .then(crash).then(restart).then(observe).then(settle("pending"))
    .expect(st.phase == "unconfirmed" and st.lease == "held" and inv_safety)
  run forgejoInlineTest = (st' = queued("inline", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(prepare).then(saveIdentity)
    .then(send).expect(st.wire.bootstrap == "snapshotBytes" and st.diagnostic.bootstrap == "none")
    .then(accept).then(claim("ours")).then(exit).then(clean).then(observe).then(settle("full"))
    .expect(st.phase == "passed" and inv_safety)
  run forgejoNamedTest = (st' = queued("named", false))
    .then(probe("remote")).then(selectHost).then(commitGrant).then(prepare).then(saveIdentity)
    .then(send).expect(st.wire.bootstrap == "namedReference")
    .then(accept).then(claim("other")).then(exit).then(clean).then(observe).then(settle("full"))
    .expect(st.phase == "unconfirmed" and st.deleteRequest == 0 and inv_safety)
}
