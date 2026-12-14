// diagnostic counterexamples; this does not change the admission policy.
module near_fit {
  import admission.* from "../../admission/admission"

  // near fit, in half-CPU units: target 680 (13.6 CPUs), busy
  // 290 (5.8), room 390 (7.8). Head needs 400 and the priority gate 200.
  // Keep the incumbent and load fixed. Each pre-threshold scan is followed
  // by the gate finishing and a fresh gate arriving before the next scan.
  action nearFitInit = {
    val b = overtakeState(1)
    s' = { ...b, queue: [0, 1], ageFirst: true, fitFirst: true,
      jobs: b.jobs.set(1, { ...small, priority: 200, lent: false }),
      running: b.running.set(2, { ...empty, pool: 0, cpu: 4, use: 290, charge: small.memory }),
      load: b.load.set(0, { ...quiet, fast: 290, slow: 290 }) }
  }
  def nearFitRefill = {
    val granted = scan
    { ...granted, queue: granted.queue.append(1), running: granted.running.set(1, empty) }
  }
  action nearFitReserve = s' = if (aged) scan else nearFitRefill
  action nearFitBackfill = s' = if (not(aged)) nearFitRefill
    else if (waiting.contains(1)) recordGrant(1, 0, scan) else s
  val inv_near_fit_work_conserving = not(aged and waiting.contains(0) and waiting.contains(1) and
    not(fits(0, 0)) and fits(1, 0) and memoryFits(1, 0)) or scan.running.get(1).pool == 0
}
