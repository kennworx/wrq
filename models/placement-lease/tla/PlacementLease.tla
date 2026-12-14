---- MODULE PlacementLease ----
EXTENDS Integers, FiniteSets, TLC

\* Hand translation of placement-lease.qnt for TLC fairness checking.
\* The .cfg uses smaller timers to enumerate the state graph. Keep the same
\* guards, two independent clocks, policy, and one optional retry.
CONSTANTS Lease, RenewPeriod, Grace, Drift, Cap, SettleBound
VARIABLE st

Runners == 1..2
Offsets == (-Drift)..Drift
Empty == [up |-> TRUE, link |-> TRUE, skew |-> 0, sent |-> 0, grant |-> 0,
          seen |-> 0, held |-> 0, phase |-> "idle", settle |-> -Drift,
          sealed |-> FALSE, removed |-> FALSE, failedCheck |-> FALSE]
Init ==
    \E peer, retry \in BOOLEAN:
        st = [up |-> TRUE, allowPeer |-> peer, retry |-> retry, epoch |-> 0,
              target |-> 0, cap |-> 0, result |-> "pending", badReport |-> FALSE,
              runners |-> [i \in Runners |-> Empty]]

Row(i) == st.runners[i]
WithRunner(s, i, r) == [s EXCEPT !.runners[i] = r]
Executing(r) == r.phase \in {"running", "stopping"}
Pending == st.result = "pending"
Allowed(i) == i = 1 \/ st.allowPeer
Dec(n, floor) == IF n > floor THEN n - 1 ELSE floor

Offer(i) ==
    /\ st.up /\ Pending /\ st.target = 0 /\ Allowed(i)
    /\ (i = 1 \/ Row(2).sent = 0)
    /\ st' = [st EXCEPT !.epoch = @ + 1, !.target = i, !.cap = Cap,
                        !.runners[i].sent = st.epoch + 1, !.runners[i].grant = Lease]
Renew(i) ==
    /\ st.up /\ Pending /\ st.target = i /\ st.cap > 0
    /\ Row(i).grant <= Lease - RenewPeriod /\ Row(i).grant > Drift
    /\ st' = [st EXCEPT !.runners[i].grant = Lease]
\* Until acceptance is confirmed, send the full offer with any refreshed grant.
\* Only this full offer authorizes first receipt; ReceiveRenew needs a live attempt.
ReceiveOffer(i, accept) ==
    LET r == Row(i) IN
    /\ r.up /\ r.link /\ r.sent > r.seen /\ r.grant > r.skew /\ ~Executing(r)
    /\ st' = WithRunner(st, i, [r EXCEPT !.seen = r.sent, !.held = r.grant,
                !.sealed = FALSE, !.removed = FALSE, !.settle = -Drift, !.failedCheck = FALSE,
                !.phase = IF accept /\ Allowed(i) THEN "running" ELSE "refused"])
ReceiveRenew(i) ==
    LET r == Row(i) IN
    /\ r.up /\ r.link /\ r.sent = r.seen /\ r.phase = "running"
    /\ r.held > r.skew /\ r.grant > r.held
    /\ st' = [st EXCEPT !.runners[i].held = r.grant]
Finish(i) ==
    /\ Row(i).phase = "running" /\ Row(i).held > Row(i).skew
    /\ st' = [st EXCEPT !.runners[i].phase = "stopped"]
SealStop(i) ==
    LET r == Row(i) IN
    /\ r.up /\ r.phase = "stopped" /\ r.held > r.skew
    /\ st' = WithRunner(st, i, [r EXCEPT !.phase = "settling", !.sealed = TRUE,
                                        !.settle = SettleBound + r.skew])
Save(i) ==
    /\ Row(i).up /\ Row(i).phase = "settling" /\ ~Row(i).removed
    /\ st' = [st EXCEPT !.runners[i].phase = "saved"]
RunnerCleanup(i) ==
    /\ Row(i).up /\ Row(i).phase = "saved"
    /\ st' = [st EXCEPT !.runners[i].phase = "cleaned", !.runners[i].removed = TRUE]
Report(i) ==
    LET r == Row(i)
        current == Pending /\ st.target = i /\ r.seen = st.epoch
        deadline == IF r.sealed THEN r.settle ELSE r.held
        s == [st EXCEPT !.runners[i].phase = "settled"]
    IN /\ st.up /\ r.link /\ r.phase \in {"cleaned", "refused"}
       /\ st' = IF current /\ ~r.failedCheck /\ deadline > Drift
                THEN [s EXCEPT !.result = IF r.sealed THEN "finished" ELSE "refused",
                               !.badReport = (deadline <= r.skew)]
                ELSE s
TakeBack(i) ==
    /\ st.up /\ Pending /\ st.target = i /\ Row(i).grant <= -Grace
    /\ st' = IF st.retry /\ st.epoch = 1 THEN [st EXCEPT !.target = 0]
             ELSE [st EXCEPT !.result = "failed"]

TickRunner(r, skew) ==
    LET held == Dec(r.held, -Drift - 2)
        settle == Dec(r.settle, -Drift)
        remove == r.phase = "stopping" \/ (r.phase = "stopped" /\ held <= skew)
                  \/ (r.phase \in {"settling", "saved"} /\ settle <= skew)
    IN [r EXCEPT !.held = held, !.skew = skew, !.grant = Dec(@, -Grace),
        !.settle = settle, !.removed = @ \/ remove,
        !.phase = CASE remove /\ r.phase # "saved" -> "expired"
                    [] r.phase = "running" /\ held <= skew -> "stopping"
                    [] OTHER -> r.phase]
Tick ==
    \E skew \in [Runners -> Offsets]:
       /\ \A i \in Runners: skew[i] >= Row(i).skew - 1
       /\ st' = [st EXCEPT !.cap = Dec(@, 0),
                           !.runners = [i \in Runners |-> TickRunner(Row(i), skew[i])]]
Expire(i) ==
    /\ Row(i).phase = "stopping"
    /\ st' = [st EXCEPT !.runners[i].phase = "expired", !.runners[i].removed = TRUE]
FailVerification(i) ==
    LET r == Row(i) IN
    /\ r.sealed /\ ~r.removed /\ ~r.failedCheck /\ r.settle > r.skew
    /\ st' = [st EXCEPT !.runners[i].failedCheck = TRUE]
RevokeSettlement(i) ==
    LET r == Row(i) IN
    /\ r.sealed /\ r.failedCheck /\ ~r.removed
    /\ st' = WithRunner(st, i, [r EXCEPT !.removed = TRUE,
              !.phase = IF r.phase = "settling" THEN "expired" ELSE r.phase])
CrashOrRestartOrigin == st' = [st EXCEPT !.up = ~@]
CrashOrRestartRunner(i) == st' = [st EXCEPT !.runners[i].up = ~@]
PartitionOrHeal(i) == st' = [st EXCEPT !.runners[i].link = ~@]

OfferAny == \E i \in Runners: Offer(i)
TakeBackAny == \E i \in Runners: TakeBack(i)
Next ==
    \/ Tick \/ CrashOrRestartOrigin \/ OfferAny \/ TakeBackAny
    \/ \E i \in Runners:
        \/ Renew(i) \/ ReceiveOffer(i, TRUE) \/ ReceiveOffer(i, FALSE) \/ ReceiveRenew(i)
        \/ Finish(i) \/ SealStop(i) \/ Save(i) \/ RunnerCleanup(i)
        \/ Report(i) \/ Expire(i) \/ FailVerification(i) \/ RevokeSettlement(i)
        \/ CrashOrRestartRunner(i) \/ PartitionOrHeal(i)

\* Time progresses even during crashes. Once the origin stays up, a continuously
\* enabled offer or take-back eventually runs. No delivery or finish fairness:
\* a healed but lossy link (or a dead runner) may yield failure, not a stuck Job.
Spec == Init /\ [][Next]_st /\ WF_st(Tick) /\ WF_st(OfferAny) /\ WF_st(TakeBackAny)
Recovered == st.up /\ \A i \in Runners: Row(i).link
Terminal == st.result \in {"finished", "refused", "failed"}
Settlement == (<>[]Recovered) => ((st.epoch > 0) ~> Terminal)
StableOutcome == Terminal => st'.result = st.result
OneOutcome == [][StableOutcome]_st

Exclusive == Cardinality({i \in Runners: Executing(Row(i))}) <= 1
NoExecutionAfterTakeBack == \A i \in Runners:
    Executing(Row(i)) => (Pending /\ st.target = i /\ st.epoch = Row(i).seen)
Expiry == \A i \in Runners:
    /\ (Row(i).phase = "running" => Row(i).held > Row(i).skew)
    /\ (Executing(Row(i)) => Row(i).held > -Drift - 1)
FreshReport == ~st.badReport
Retention == \A i \in Runners:
    LET r == Row(i) IN
    r.sealed => (~Executing(r) /\ ((r.removed /\ r.settle > r.skew) =>
                                      (r.failedCheck \/ r.phase \in {"cleaned", "settled"})))
Recoverable ==
    /\ st.epoch \in 0..2
    /\ (st.target = 0 => (Pending /\ st.epoch <= 1))
    /\ (st.target # 0 => Row(st.target).sent = st.epoch)
    /\ st.epoch = CHOOSE n \in 0..2:
           (\E i \in Runners: Row(i).sent = n) /\ (\A i \in Runners: Row(i).sent <= n)
Policy == \A i \in Runners: Row(i).sent > 0 => Allowed(i)
LocalRetryAfterPeer == Row(2).sent = 2 => Row(1).sent = 1
====
