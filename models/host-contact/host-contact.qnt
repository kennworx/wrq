// One configured host and one container job, from queue to terminal outcome.
// HostContact::step and job_contact (wrq-core) supply the contact transitions;
// pool_contact.rs (wrq-coordinator) applies them and resets clocks on restart.
// One exclusive reservation stands for the CPU/memory an attempt may still use.
// Cleanup proof releases it, even after an independent host-lost verdict.
// A replacement competes for that same capacity. No transport, pooling, explicit resubmission,
// non-default policies, clock reversal or saturation. The clock ranges over a
// finite set of millisecond boundaries; restart and repeated replies are allowed.
// Safety only: the model does not assume ticks or replies eventually arrive.
module host_contact {
  type Job = { running: bool, lostSince: int, verdict: str, ends: int }
  type Input = { event: str, at: int }

  var s: { event: str, now: int, seen: int, host: str, silentSince: int,
           available: bool, hostEffects: List[str], job: Job, jobEffect: str,
           placedUnavailable: bool, beforeJob: Job, expiryDue: bool,
           occupied: bool, reserved: bool, replacement: bool }

  pure val queued = { running: false, lostSince: -1, verdict: "none", ends: 0 }
  pure val silentAfter = 30000
  pure val downAfter = 120000
  pure val grace = 600000

  action init = s' = {
    event: "init", now: 0, seen: 0, host: "up", silentSince: -1, available: false,
    hostEffects: [], job: queued, jobEffect: "Keep", placedUnavailable: false,
    beforeJob: queued, expiryDue: false,
    occupied: false, reserved: false, replacement: false,
  }

  pure def end(job: Job, verdict: str): Job = {
    running: false, lostSince: -1, verdict: verdict, ends: job.ends + 1,
  }

  action advance(input: Input): bool = {
    val e = input.event
    val t = input.at
    val silence = s.seen + silentAfter
    val host = if (e == "answer" or e == "restart") "up"
      else if (e != "tick") s.host
      else if (t >= silence + downAfter) "down"
      else if (t >= silence) "silent"
      else "up"
    val available = if (e == "restart") false
      else if (e == "answer") true
      else s.available and host == "up"
    val changes = if (e == "answer" and s.host != "up") ["Returned"]
      else if (e == "tick" and s.host == "up" and host == "down") ["WentSilent", "WentDown"]
      else if (e == "tick" and s.host == "up" and host == "silent") ["WentSilent"]
      else if (e == "tick" and s.host == "silent" and host == "down") ["WentDown"]
      else []
    val since = if (s.job.lostSince >= 0) s.job.lostSince else silence
    val effect = if (not(s.job.running) or (e != "answer" and e != "tick")) "Keep"
      else if (e == "answer" and s.job.lostSince >= 0) "Settle"
      else if (host == "up") "Keep"
      else if (t >= since + grace) "EndHostLost"
      else if (s.job.lostSince < 0) "MarkLostContact"
      else "Keep"
    val place = e == "place" and s.available and not(s.replacement)
      and not(s.job.running) and s.job.verdict == "none"
    val cleaned = (e == "observe" and s.job.running)
      or (e == "cleanup" and s.available and s.job.verdict == "host lost")
    val job = if (place) { ...s.job, running: true }
      else if (e == "observe" and s.job.running) end(s.job, "observed")
      else if (effect == "EndHostLost") end(s.job, "host lost")
      else if (effect == "MarkLostContact") { ...s.job, lostSince: since }
      else if (effect == "Settle") { ...s.job, lostSince: -1 }
      else if (e == "restart" and s.job.lostSince >= 0) { ...s.job, lostSince: t }
      else s.job
    all {
      t >= s.now,
      // A terminal runner observation is delivered after its answer is counted.
      e != "observe" or s.available,
      s' = {
        event: e, now: t, seen: if (e == "answer" or e == "restart") t else s.seen,
        host: host, silentSince: if (host == "up") -1 else silence,
        available: available, hostEffects: changes, job: job, jobEffect: effect,
        placedUnavailable: s.placedUnavailable or (e == "place" and job.running
          and not(s.job.running) and (not(s.available) or s.host != "up")),
        beforeJob: s.job,
        // The obligation comes from the input and pre-state, not the returned effect.
        expiryDue: e == "tick" and s.job.running and t >= s.seen + silentAfter
          and t >= (if (s.job.lostSince < 0) s.seen + silentAfter else s.job.lostSince) + grace,
        occupied: place or (s.occupied and not(cleaned)),
        reserved: place or (s.reserved and not(cleaned)),
        replacement: s.replacement or (e == "replace" and s.available and not(s.reserved)),
      },
    }
  }

  action step = {
    nondet event = Set("place", "tick", "answer", "observe", "restart", "cleanup", "replace")
      .filter(e => e != "observe" or s.available).oneOf()
    nondet at = Set(0, 29999, 30000, 149999, 150000, 599999, 600000, 629999,
      630000, 630001, 660000, 1199999, 1200000).filter(t => t >= s.now).oneOf()
    advance({event: event, at: at})
  }

  val inv_end_once = s.job.ends <= 1
  val inv_running_not_ended = not(s.job.running and s.job.ends > 0)
  val inv_placement = not(s.placedUnavailable)
  val inv_settlement = all {
    (s.job.ends == 1) == (s.job.verdict == "observed" or s.job.verdict == "host lost"),
    s.job.lostSince < 0 or (s.job.running and s.job.verdict == "none"),
    s.jobEffect != "EndHostLost" or s.job.verdict == "host lost",
    s.jobEffect != "Settle" or (s.job.running and s.job.lostSince < 0),
  }
  val inv_required_end = {
    val expected = if (s.event == "observe" and s.beforeJob.running) "observed"
      else if (s.expiryDue) "host lost" else "none"
    if (expected == "none")
      s.job.ends == s.beforeJob.ends and s.job.verdict == s.beforeJob.verdict
    else
      not(s.job.running) and s.job.ends == s.beforeJob.ends + 1 and s.job.verdict == expected
  }
  val inv_restart = s.event != "restart" or all {
    not(s.available),
    s.job == (if (s.beforeJob.lostSince >= 0) { ...s.beforeJob, lostSince: s.now } else s.beforeJob),
  }
  val inv_no_false_return = s.event != "tick" or s.beforeJob.lostSince < 0 or s.expiryDue
    or s.job == s.beforeJob
  // Expiry or a reply without cleanup proof cannot free occupied capacity.
  val inv_no_occupied_reuse = not(s.occupied) or (s.reserved and not(s.replacement))
  val inv_reply_retains_reservation = s.event != "answer" or not(s.beforeJob.running)
    or s.job == { ...s.beforeJob, lostSince: -1 }
  // r[verify cluster.host-contact]
  val inv_safety = and {
    inv_end_once, inv_running_not_ended, inv_placement, inv_settlement, inv_required_end,
    inv_restart, inv_no_false_return, inv_reply_retains_reservation, inv_no_occupied_reuse,
  }
}

// Deterministic histories for ITF replay. They use the same transition and invariant
// as the bounded simulation above, not a second implementation of the model.
module replay {
  import host_contact.*
  var index: int

  action replayInit = all { init, index' = 0 }
  action scripted(inputs: List[Input]): bool = all {
    index < inputs.length(),
    advance(inputs[index]),
    index' = index + 1,
  }
  pure def tick(at: int): Input = {event: "tick", at: at}
  pure def answer(at: int): Input = {event: "answer", at: at}
  pure def place(at: int): Input = {event: "place", at: at}
  pure def observe(at: int): Input = {event: "observe", at: at}
  pure def restart(at: int): Input = {event: "restart", at: at}
  pure def replace(at: int): Input = {event: "replace", at: at}
  pure def cleanup(at: int): Input = {event: "cleanup", at: at}

  action returns = scripted([
    tick(150000), place(150000), answer(150000), place(150000),
    tick(179999), tick(180000), answer(780000), tick(780000),
    tick(930000), answer(1410001), observe(1410001), observe(1410001),
    restart(1410001), place(1410001),
  ])
  action expires = scripted([
    answer(0), place(0), tick(29999), tick(30000), tick(149999), tick(150000),
    tick(629999), tick(630000), answer(630000), observe(630000), place(630000),
    replace(630000), cleanup(630001), replace(630001),
  ])
  action restarts = scripted([
    answer(0), place(0), tick(150000), restart(600000), tick(629999),
    tick(630000), answer(630001), tick(780001), restart(1230000),
    answer(1259999), observe(1259999),
  ])
  action restartExpires = scripted([
    answer(0), place(0), tick(150000), restart(600000), tick(630000),
    place(630000), tick(1199999), tick(1200000), answer(1200001), observe(1200001),
  ])
}
