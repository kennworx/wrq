# Accounting for shared capacity

Design for, following the owner's
2026-12-05 direction in the pool decisions
and the coordination map. This is a proposal,
not a description of shipped accounting. Start with trusted peers, each with its own mgr
(coordinator), ledger and hosts. Local jobs still come first on local hardware; peer jobs
use spare capacity under the planned peer accept policy
(,
). Accounting does not grant access.

## What the origin records

Keep a record in the **origin mgr's durable ledger** when a job attempt ends, even if the
job failed, timed out, was cancelled after starting, or ended at a checkpoint. The job's
record references its finished attempts; its totals are derived from those attempts, not
counted again. A resume or re-run uses a new attempt identity. A cache hit, a new reference
to a cached model, or a cancellation before admission adds no use. An accepted placement
proved never to have started records zero use and no execution end time; an accepted
placement with no proof either way is unknown, not zero.

| Field | Meaning |
| --- | --- |
| Owner | The [job owner label](../mdbook/reference/glossary.md#jobs-inputs--lifecycle) from, as recorded by the origin, or absent. It is unverified display metadata, not a peer identity or a balance key. |
| Origin and executing mgr | Stable mgr identities; for peers, the authenticated keys from the offer. In the first version each key represents one participating owner's site; a friendly name is display only. |
| Job and attempt | Origin-scoped job id in the origin ledger, plus an opaque attempt id and the accepted placement lease identity for matching across mgrs. |
| Host | The actual executing host, identified by an opaque stable id scoped to the executing mgr. Do not group by hostname or address. The origin records the host binding from the accepted placement before execution. |
| Kind and outcome | Job kind and how the attempt ended. Record loss at the origin separately from an eventual execution report. |
| CPU-seconds | Actual CPU time of the attempt's containers, sidecars included: one CPU busy for one second contributes one CPU-second. Prefer cumulative CPU counter deltas from a verified whole-job cgroup, otherwise sum container deltas. Never add both. Not the CPU declaration times elapsed time. |
| Memory-seconds | Integral of memory charged to the job's cgroups, including page cache, in byte-seconds; display in GiB-seconds. Use interval mean bytes times covered seconds, counting the whole job once. Include memory still charged during a freeze. |
| Memory peak | The attempt's [run figures](../mdbook/reference/glossary.md#client-logs-telemetry--testing) memory peak, in bytes, with its measurement method. Useful for inspecting a job, not additive and not a substitute for memory-seconds. |
| Wall time | Elapsed time on the executing host from first job container start to last job container exit, including freezes but excluding queue time and time between attempts. Use a duration measured on that host; also keep the execution end time in UTC for grouping. |
| Measurement coverage | For each resource, whether known, partial or unknown, and the covered versus expected intervals or counter spans. Keep known partial use for inspection; do not fill gaps with zeros, quotas, or peak memory times wall time. |

Reuse runner observations and the measurements behind the [job meter](../mdbook/reference/glossary.md#jobs-inputs--lifecycle)
where their coverage is known, but settle a separate per-attempt record before samples or
containers disappear. Do not derive a host breakdown from a job meter already summed across
attempts. Version the measurement rules. Shared image builds, pre-start pulls, and overhead
from the runner and host are outside the first balance; don't assign their use to one job.
Start reporting at rollout, with no estimate for historical jobs. Jobs claimed directly from a
forge are local to the claiming mgr for this design: even when multiple sites poll a forge,
a claim is not a peer placement and creates no bilateral entry.

## Capacity statement

For a peer placement, the executing mgr measures and keeps a durable **capacity statement**
for the finished attempt and sends it to the origin. The origin stores the original signed
bytes alongside the attempt in its ledger; the executing mgr keeps the same statement for
its view of capacity given. There is no shared ledger. Local execution uses the same
measurement rules without a peer statement. Keep statements and reconciliation evidence
independently of job logs and raw samples. A peer can resend after a lost reply or restart;
expiration of a job's logs does not justify discarding an unacknowledged statement.

Sign a canonical, versioned payload with the executing mgr's authenticated peer key,
separated from other signed messages by a statement type. Bind the origin key, executing
key, opaque attempt id, accepted lease identity, host id, kind, execution disposition and
outcome, end time, durations, resource totals and coverage. Sign the memory peak separately
as bytes and its measurement method (kernel peak, sampled fallback, or both across
containers). If unavailable, record `unknown` instead of a value and method; neither zero
nor memory-seconds stands in for a missing peak. Use fixed units and precision for signed
values (for example integer microseconds for CPU and wall time and integer byte-seconds
for memory); round once before signing, not independently at each ledger.
Keep the origin's owner label local. Statements and acknowledgments need no project or
job name, worktree path, job contents, logs or credentials. A signature proves who made
the claim and that it was not altered; it does not prove a peer metered its host honestly.

## How a mismatch is detected

1. **Match execution.** Verify the format and signature with the key bound to the accepted
   placement. Check both mgr identities, attempt, lease, host and kind against that placement,
   not against the host of a later re-run. Check that units, ranges and coverage are coherent
   (for example, no negative use, and a proved non-start cannot report nonzero use). Compare
   the reported execution disposition and outcome with any independent evidence the origin
   retained. A different host, authenticated signer, lease or conflicting execution fact is
   a mismatch; a valid signature alone cannot override that evidence.
2. **Match what each side kept.** Use `(origin key, attempt id)` as the idempotency key.
   Identical signed payloads on replay count once. Two different payloads signed by the
   bound executor for that key are disputed, not last-write-wins: keep both, mark the field
   differences, and remove the attempt from agreed totals. The origin stores the result
   durably before sending it on the authenticated channel. The result includes the
   attempt identity, signed payload digest (or the conflicting digests), status and a
   per-attempt revision that increases on each change. A replay of a statement returns
   the latest result, not the original acceptance.

   The executor checks the result against the bound origin and attempt, counts use only
   if the latest result accepts its exact payload digest, and confirms the revision only
   after storing it durably. A newer disputed result removes the attempt as soon as it
   is stored, even if the executor has only one of the conflicting statements. Older
   revisions are ignored and identical results at the same revision are idempotent. If two
   results at the same revision contradict each other, keep the row excluded at that
   revision and flag it for review; replay of either result cannot restore it.

   The origin keeps sending its latest result until the bound executor confirms that
   attempt and revision. On reconnect, compare retained attempt ids, payload digests and
   latest results (revision and status) in the reporting window and replay what's missing. Keep the latest revision on both sides
   for as long as the row can contribute to a report; a replay does not reopen an expired
   row. Reconcile rows, not rounded totals. Neither site waits for reconciliation to admit
   or finish work.
3. **Keep loss distinct from disagreement.** A finished origin record with no final statement
   is pending, including after lease expiry. Expiry is not proof of non-start. A late statement
   can account for use by that exact attempt if it passes the checks, but cannot change the
   job outcome, renew the lease, or replace the accounting for a later attempt. The origin's
   `host lost` outcome alone isn't a contradiction of a peer reporting measured work before
   it stopped. Conflicting evidence or an unresolvable gap stays visible for operator review;
   don't silently choose one value or treat the gap as zero.

## First policy: show the balance, don't enforce it

Show each owner a read-only **bilateral capacity balance** from their own mgr, by
counterparty and executing host, with a kind breakdown. Include local own-use separately
(by host and, for local inspection, by recorded owner label, with an unlabeled group).
For each peer, show **used** (our attempts
on their hosts), **given** (their attempts on ours), and **net given = given − used**. A
positive number means we provided more of that resource than we used. Each verified attempt
contributes the same measurements on both sides, in opposite directions. Do not net across
unrelated peers or convert CPU-seconds and GiB-seconds into one score. Raw CPU time is not a
measure of equal work across different hardware.

Use an explicit UTC window by execution end time, assigning the whole attempt to its finish
window. Show the dates and whether the report is incomplete. Count matched statements with
complete measurements in each resource's totals, using the latest known reconciliation
result. Show pending, partial and disputed records separately, without marking either resource
settled just because the other is known. Show unresolved attempts without an execution
end time separately from the window totals. During a partition, an executor may still have an
older acceptance; show the last successful reconciliation time and flag results not confirmed
by the executor or not checked since contact was lost. Totals mirror for the same window once
both sites have the same statements and results, not while messages are outstanding. A late
statement can change a previous report within retention.
Start with local operator access to the report, not a public page or another peer's records.

Example: A runs its container job on B's host `b1` using 120 CPU-seconds and 240 GiB-seconds.
B runs its Quint job on A's host `a1` using 180 CPU-seconds and 150 GiB-seconds. Both statements
match and fall inside the selected window:

| View | Used (CPU-s; GiB-s) | Given (CPU-s; GiB-s) | Net given (CPU-s; GiB-s) |
| --- | ---: | ---: | ---: |
| A looking at B | 120; 240 (`b1`) | 180; 150 (`a1`) | +60; −90 |
| B looking at A | 180; 150 (`a1`) | 120; 240 (`b1`) | −60; +90 |

Replaying B's statement for `b1` does not increase the 120 or 240. If its CPU measurement is
complete but its memory coverage is partial, A still shows 120 CPU-seconds used on `b1`;
it shows partial memory separately and labels the memory net incomplete rather than claiming
A gave 150 GiB-seconds more than it used.

Dispute example: A accepts B's statement for `b1` at revision 1 and B counts it.
A then finds conflicting execution evidence, excludes the row and records disputed at
revision 2. The first delivery of revision 2 is lost. On reconnect B receives and persists
revision 2, excludes the row, and confirms revision 2. A delayed acceptance at revision 1
arrives after that, even after B restarts: B ignores it, and `b1` stays out of both totals.

The balance is neither a debt nor an input to priority, placement, or admission. It does not
change per-job quotas, the local-first rule, leases, or a peer's configured accept limits.

| Later option | Trade-off |
| --- | --- |
| Credits | Earn credit by giving and spend it by using. This rewards reciprocity, but needs agreed units or conversion rates, rules for hardware differences and expiry, and dispute handling before credit can affect decisions. |
| Quotas | Set a CPU-time and/or memory-time allowance per peer per window, distinct from per-job limits. It bounds one peer's share without pricing resources, but a rule based only on finished attempts cannot bound use in flight; enforcement would need reservations and a policy for unused allowances. |
| Plain best effort | Leave sharing to local-first placement, accept policy and spare capacity. It is simple and keeps working during partitions, but offers no assurance of reciprocity. Keep the report so owners can see a persistent imbalance and adjust policy themselves. |

## Questions for the owner before implementing

- **Whose use is attributable?** Start with one participating owner per authenticated mgr
  key. Do not treat `Source.owner` as proof of a person; splitting a site's balance among
  people would require a separate verified identity decision. If a key changes, require
  operator-confirmed continuity rather than merging by display name.
- **How long should owners be able to compare records, and who sees them?** Start with a
  30-day UTC report and 90 days of locally retained reconciliation evidence, visible only
  to each site's operator. Exchange only evidence for placements between the two sites.
  Disclose periods outside retained coverage instead of reporting zero for them.
- **What if measurement is incomplete or a peer disagrees?** Show the gap, retain both
  sides' evidence and leave resolution to the operators. Start with the trusted peers
  already agreed in the pool decisions; do not interpret signed claims as independent
  evidence of use by a stranger.
- **Should an imbalance ever change priority?** Not initially. Review the separate CPU
  and memory figures and the mismatch rate over a trial. Stay with best effort if there is
  no persistent problem; if one site's use needs a bound, try a per-peer allowance before
  credits. Decide on hardware normalization only if the owner wants an enforceable exchange.

This page specifies accounting only. It changes no job form, peer contract, metric store,
admission rule or report implementation.
