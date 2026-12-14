// Directed counterexamples and witnesses for the admission rules.
module admission_traces {
  import admission.* from "../admission"
  import admission_service.* from "../admission"
  import admission_ids.* from "../admission"

  run service_old_list_live_grantTest = serviceInit.then(runnerEnds).then(serviceTime)
    .then(settleEnd).then(serviceTime).then(serviceTime).then(serviceTime)
    .expect(snapshotAge == 3 and svc.list.running == Set() and svc.ledger == Set())
    .then(serviceScan)
    .expect(svc.ledger == Set(waiter) and svc.list.running == Set() and
      svc.decision == "grant" and inv_live_admission)
    .then(publishAfterScan).expect(snapshotAge == 0 and svc.list.running == Set(waiter))

  run service_unobserved_end_refusesTest = serviceInit.then(runnerEnds)
    .then(serviceTime).then(serviceTime).then(serviceTime).then(serviceScan)
    .expect(snapshotAge == 3 and svc.list.running == Set(incumbent) and
      svc.decision == "wait" and inv_live_admission)
    .then(publishAfterScan).then(serviceTime).then(settleEnd).then(serviceScan)
    .expect(svc.ledger == Set(waiter) and svc.decision == "grant" and not(inv_service_deadline))

  run ids_exclusive_stops_at_lent_idsTest = idsSetup(true, false)
    .then(queueId(plainJob)).then(tryId(plainJob))
    .then(queueId(tlaJob)).then(tryId(tlaJob))
    .then(queueId(quintJob)).then(tryId(quintJob))
    .expect(ids.waiting == Set(tlaJob, quintJob) and idGrant(plainJob).cpuset == Set(1, 2))
    .then(endId(plainJob)).then(tryId(tlaJob)).then(tryId(quintJob))
    .expect(idGrant(tlaJob).cpuset == Set(1) and idGrant(quintJob).cpuset == Set(2) and
      inv_exclusive_ids)

  run ids_exclusive_loan_above_capTest = idsSetup(false, false)
    .then(queueId(capJob)).then(tryId(capJob))
    .expect(idGrant(capJob).route == "exclusive" and idGrant(capJob).cpuset == Set(2) and
      inv_exclusive_ids)

  run ids_lent_entry_and_growthTest = idsSetup(true, false)
    .then(queueId(perfJob)).then(tryId(perfJob))
    .expect(ids.waiting == Set(perfJob))
    .then(queueId(tlaJob)).then(tryId(tlaJob)).then(tryId(perfJob))
    .expect(idGrant(perfJob).cpuset == Set(2) and inv_lent_entry and inv_exclusive_ids)
    .then(endId(tlaJob)).then(growIds)
    .expect(idGrant(perfJob).cpuset == Set(1, 2) and inv_lent_entry and
      not(inv_lent_kind_after_growth) and inv_exclusive_ids)

  run ids_lent_ci_opt_inTest = idsSetup(true, false).then(queueId(ciJob)).then(tryId(ciJob))
    .expect(ids.waiting == Set(ciJob))
    .then(idsSetup(true, true)).then(queueId(ciJob)).then(tryId(ciJob))
    .expect(idGrant(ciJob).route == "lent" and inv_lent_entry)

  action replace(j) = finish(j).then(submit(j, small)).then(tick)
    .expect(member(j).pool == (if (j == 5) 1 else 0) and waiting.contains(0))
    .then(use(j, 130)).then(reflected(j))

  run live_shape_deployedTest = liveDeployedInit
    .expect(declared(0) == 8 and room(0) == 160 and room(1) == 210)
    .then(replace(1)).then(replace(2)).then(replace(3)).then(replace(4)).then(replace(5))
    .then(tick)
    // The loop returns to the same resources and queue with a reason now sampled.
    .expect(s == { ...liveState(false), reasons: slots.mapBy(j => if (j == 0) "CPU admission" else "") }
      and inv_safety)

  run live_shape_fixedTest = liveFixedInit
    .then(finish(1)).then(submit(1, small)).then(tick)
    .expect(s.reserved == 0 and waiting.contains(1) and s.probing == Set())
    .then(finish(2)).then(tick)
    .expect(s.probing == Set(0) and waiting == Set(0, 1))
    .then(probeReady(0)).then(tick)
    .expect(member(0).pool == 0 and waiting.contains(1) and inv_safety)

  action emptyFit(fixed) = if (fixed) init else deployedInit
  action fitsAfterProbe(fixed) = emptyFit(fixed).then(submit(0, big)).then(tick)
    .expect(not(inv_fits_next_tick) and waiting.contains(0) and s.probing == Set(0))
    .then(probeReady(0)).then(tick).expect(member(0).pool == 0)
  run fits_deployedTest = fitsAfterProbe(false)
  run fits_fixedTest = fitsAfterProbe(true)

  // changed the reason, not CPU admission. On either rule revision,
  // a ready head fits idle pools; a busy slow window can rule out both pools.
  action readyIdle(fixed) = emptyFit(fixed).then(submit(0, { ...big, ready: true }))
  action readyBusy(fixed) = readyIdle(fixed)
    .then(sample(0, 1, 464, 0)).then(sample(1, 1, 348, 0))
  run ready_idleTest = readyIdle(false).then(tick)
    .expect(inv_fits_next_tick and member(0).pool == 0)
    .then(readyIdle(true)).then(tick)
    .expect(inv_fits_next_tick and member(0).pool == 0)
  run busy_slow_windowTest = readyBusy(false).then(submit(1, small)).then(tick)
    .expect(waiting.contains(0) and member(1).pool == 0)
    .then(readyBusy(true)).then(submit(1, small)).then(tick)
    .expect(waiting.contains(0) and member(1).pool == 0)

  action probeHandoff(fixed) = (s' = incident(fixed))
    .then(sample(0, 180, 180, 0)).then(sample(1, 160, 160, 0))
    .then(submit(1, small))
    .expect(room(0) == 500 and room(1) == 350 and fits(0, 0) and fits(1, 0))
  run probe_handoffTest = probeHandoff(false).then(tick)
    .expect(s.probing == Set(0) and waiting == Set(0) and member(1).pool == 0 and room(0) == 300)
    .then(probeReady(0)).then(tick).expect(waiting == Set(0))
    .then(probeHandoff(true)).then(tick)
    .expect(s.probing == Set(0) and waiting == Set(0, 1) and room(0) == 500)
    .then(tick).expect(s.probing == Set(0) and waiting == Set(0, 1))
    .then(probeReady(0)).then(tick)
    .expect(member(0).pool == 0 and waiting == Set(1) and inv_safety)

  pure val tiny = { ...small, cpu: 1, lent: false }
  action fullQuiet = (s' = { ...liveState(true), queue: [] })
    .then(use(1, 0)).then(use(2, 0)).then(use(3, 0)).then(use(4, 0))
  action firstOverbook = fullQuiet.then(submit(0, tiny)).then(tick)
    .expect(declared(0) == 9 and member(0).certified and member(0).ramp and inv_safety)
    .then(submit(6, tiny))
  run unsettled_overbookTest = firstOverbook.then(tick)
    .expect(room(0) == 580 and waiting.contains(6) and inv_safety)
    .then(reflected(0)).then(tick).expect(waiting.contains(6))
    .then(settle(0)).then(tick).expect(declared(0) == 10 and inv_safety)
  // Bypass selection as if its pending-start veto had regressed.
  run unsettled_certificateTest = firstOverbook.then(s' = recordGrant(6, 0, s))
    .expect(declared(0) == 10 and member(6).over and not(member(6).certified) and
      not(inv_declarations) and not(inv_safety))

  run tmpfs_deployed_silent_waitTest = memoryDeployedInit.then(submit(0, incidentDemand)).then(tick)
    .expect(room(0) == 800 and freeMemory == 20480 and waiting == Set(0) and not(inv_no_silent_wait))
    .then(tick).then(tick).then(tick)
    .expect(waiting == Set(0) and s.reasons.get(0) == "tests pool (generic)" and
      s.silent == Set(0) and s.reserved == -1)

  // A CPU-only exclusive pin does not need a sample from the empty ledger.
  run tmpfs_deployed_names_exclusive_capTest = (s' = memoryState(true, true))
    .then(submit(0, aboveExclusiveCap)).then(tick)
    .expect(waiting == Set(0) and s.reasons.get(0) == "exclusive cap" and inv_no_silent_wait)

  action startTmpfs = memoryFixedInit.then(submit(0, incidentDemand)).then(tick)
  run tmpfs_pool_startTest = startTmpfs
    .expect(capacity(0) == 8 and s.memory.poolCap == 8192 and member(0).pool == 0 and
      member(0).charge == 10816 and freeMemory == 9664 and inv_no_silent_wait and inv_safety)

  run tmpfs_host_memory_waitTest = startTmpfs.then(reflected(0)).then(submit(1, incidentDemand)).then(tick)
    .expect(waiting == Set(1) and s.reasons.get(1) == "host memory" and freeMemory == 9664 and inv_safety)
    .then(finish(0)).then(tick)
    .expect(member(1).pool == 0 and freeMemory == 9664 and inv_no_silent_wait and inv_safety)

  action exclusiveLending = s' = memoryState(false, true)
  run tmpfs_cap_routesTest = memoryFixedInit.then(submit(0, abovePoolCap)).then(tick)
    .expect(waiting == Set(0) and s.reasons.get(0) == "pool cap" and inv_no_silent_wait)
    .then(exclusiveLending).then(submit(0, abovePoolCap)).then(tick)
    .expect(member(0).pool == exclusiveRoute and member(0).charge == 11840 and inv_safety)
    .then(finish(0)).then(sample(0, 800, 800, 0)).then(submit(0, aboveExclusiveCap)).then(tick)
    .expect(waiting == Set(0) and s.reasons.get(0) == "exclusive cap" and inv_no_silent_wait)

  pure val younger = { ...small, cpu: 6, lent: false }
  run cap_blocked_head_does_not_reserveTest = memoryFixedInit.then(submit(0, abovePoolCap))
    .then(tick).then(tick).then(submit(1, younger)).then(tick)
    .expect(s.reserved == -1 and s.reasons.get(0) == "pool cap" and member(1).pool == 0)

  // With lent pooling off, SmallestBlocked only lets strictly smaller jobs skip the head.
  run memory_blocked_head_releases_reservationTest = exclusiveLending
    .then(sample(0, 500, 500, 0)).then(submit(3, { ...small, cpu: 4 })).then(tick)
    .expect(member(3).pool == exclusiveRoute and declared(exclusiveRoute) == 4)
    .then(submit(0, { ...incidentDemand, lent: true }))
    .then(tick).then(tick).then(tick).expect(s.reserved == 0 and waiting == Set(0))
    .then(submit(1, { ...abovePoolCap, cpu: 2 }))
    .expect(job(1).cpu < job(0).cpu)
    .then(tick).expect(member(1).pool == exclusiveRoute and charge(0) > freeMemory)
    .then(sample(0, 200, 200, 0)).then(submit(2, { ...small, lent: false }))
    .expect(job(2).cpu < job(0).cpu and fits(0, 0) and fits(2, 0) and s.reserved == 0 and
      room(0) < 100 * (job(0).cpu + job(2).cpu))
    .then(tick).expect(s.reserved == -1 and s.reasons.get(0) == "host memory" and member(2).pool == 0)

  run timed_burst_pendingTest = timedPendingInit
    .expect(declared(0) == 6 and room(0) == 40 and waiting.contains(0))
    .then(timedStep).expect(waiting.contains(0) and loadElapsed(1) == 1 and rampActive(1))
    .then((rampMax - 1).reps(_ => timedStep))
    .expect(waiting.contains(0) and not(reserves(1)) and not(covered(6)) and room(0) == 610)
    .then(timedStep).expect(member(0).pool == 0 and inv_bounded_head)

  run timed_late_confirmationTest = timedLateInit
    .then(lateAt.reps(_ => timedLateStep))
    .expect(waiting.contains(0) and loadElapsed(1) == 0 and rampActive(1) and room(0) == 340)
    .then((rampMax - lateAt - 1).reps(_ => timedLateStep))
    .expect(waiting.contains(0) and rampActive(1) and covered(1) and room(0) == 360)
    .then(timedLateStep)
    .expect(waiting.contains(0) and not(reserves(1)) and room(0) == 640)
    .then(timedLateStep).expect(not(inv_unreached_timed_start))

  run timed_slow_windowTest = (s' = confirmedBurst(0, 800, 0, true))
    .expect(not(settled(0)) and s.load.get(0).slow == 673)
    .then(timedStep).then(timedStep).then(timedStep)
    .expect(settled(0) and waiting.contains(0) and room(0) == 357)
    .then(timedStep).expect(room(0) == 484 and waiting.contains(0))
    .then(timedStep).expect(member(0).pool == 0)

  run timed_reservation_ageTest = (s' = confirmedBurst(rampMax, lowLoad, reserveAfter, false))
    .expect(not(protect) and not(covered(6)))
    .then(timedStep).expect(protect and s.reserved == -1)
    .then(timedStep).expect(s.reserved == 0 and waiting.contains(0))
    .then(timedStep).then(timedStep).then(timedStep).expect(not(covered(6)))
    .then(timedStep).expect(covered(6) and rampActive(6) and room(0) == 70)

  run overtaking_reservation_ageTest = (s' = overtakeState(reserveAfter))
    .then(submit(1, { ...small, lent: false })).expect(not(protect))
    .then(tick).expect(member(1).pool == 0 and s.overtakes == 1)
    .then(finish(1)).then(submit(1, { ...small, lent: false })).expect(protect)
    .then(tick).expect(s.reserved == 0 and waiting == Set(0, 1) and s.overtakes == 1)
    .then(sample(0, 0, 0, 0)).then(tick).expect(member(0).pool == 0 and s.overtakes == 1)

  run priority_streamTest = priorityInit
    .then(submit(1, { ...small, priority: 1 })).then(tick).then(finish(1))
    .then(submit(1, { ...small, priority: 1 })).then(tick).then(finish(1))
    .expect(s.queue == [0] and s.running == slots.mapBy(_ => empty) and
      not(s.tickBit) and not(inv_fits_next_tick))
}
