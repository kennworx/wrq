// The lease holder (`replication::lease::Holder`) on its own clock: the three rules it implements and nothing of the grantor,
// the drift or the margin. `README.md` says which rules of `tla/replication/Lease.tla` it narrows.
module holder {
  // Lease duration in ticks.
  pure val LEASE = 3

  pure def max(a: int, b: int): int = if (a > b) a else b

  var now: int
  var valid_until: int
  var released: bool
  // Whether `Holder::may_act(now)` answers true: set by every action, so the replay compares it after every step.
  var acting: bool
  // Ghosts: what the witnesses read. The code has no such state.
  var lapsed: bool
  var revived: bool
  var stale_renewal: bool
  var renewed_after_release: bool

  action init = all {
    now' = 0,
    valid_until' = 0,
    released' = false,
    acting' = false,
    lapsed' = false,
    revived' = false,
    stale_renewal' = false,
    renewed_after_release' = false,
  }

  // Sets every variable from the state an action leaves: `acting` and the ghosts follow from it.
  action settle(n: int, v: int, r: bool, stale: bool, after_release: bool): bool = {
    val act = not(r) and n < v
    all {
      now' = n,
      valid_until' = v,
      released' = r,
      acting' = act,
      lapsed' = (lapsed or (acting and not(act) and not(r))),
      revived' = (revived or (act and lapsed)),
      stale_renewal' = (stale_renewal or stale),
      renewed_after_release' = (renewed_after_release or after_release),
    }
  }

  // Leave one tick beyond the job's `now <= 6` constraint so dropping it changes the search.
  action tick = all { now < 7, settle(now + 1, valid_until, released, false, false) }

  // The grantor answered a renewal sent at `sent_at`: never after the clock, and an older answer than the last is reachable.
  action renew = {
    nondet sent_at = max(0, now - LEASE).to(now).oneOf()
    settle(now, max(valid_until, sent_at + LEASE), released, sent_at + LEASE < valid_until, released)
  }

  action release = all {
    not(released),
    settle(now, valid_until, true, false, false),
  }

  action step = any {
    tick,
    renew,
    release,
  }

  // Invariants: each must hold.
  val ReleasedNeverActs = released implies not(acting)
  val EndsWithinALeaseOfNow = valid_until <= now + LEASE
  val WitnessHistoryConsistent = and {
    revived implies lapsed,
    stale_renewal implies (valid_until > LEASE),
    renewed_after_release implies released,
  }

  // Witnesses: each must be violated, so the model provably reaches the case.
  // The one clock reading where `now < valid_until` and `now <= valid_until` differ.
  val NeverAtTheEnd = not(not(released) and valid_until > 0 and now == valid_until)
  // Acting again after a lapse, which `Holder` allows (its caller drops its writers first).
  val NeverRevived = not(revived)
  // A renewal answering a send older than the lease already held, which the `max` keeps out.
  val NeverStaleRenewal = not(stale_renewal)
  // A renewal once released, which must leave `acting` false.
  val NeverRenewedAfterRelease = not(renewed_after_release)
}
