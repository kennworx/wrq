------------------------ MODULE HistoryRefresh ------------------------
EXTENDS Naturals, FiniteSets

\* Liveness companion to history-refresh.qnt. Four working-set jobs, in ID
\* order: unreadable ledger row, missing runner record, update, expiry.
\* One host, no load holds. The first two stay broken forever. In the rebuild
\* case 3 and 4 are missing too: after a confirmed miss, 3 returns at its old
\* version and 4 publishes only an expiry marker. Otherwise they change live.
\* Fold the recovery read into dispatch; a write can overtake its reply.
CONSTANT Batch
Jobs == 1..4
Healthy == {3, 4}
VARIABLES cursor, inflight, old, probe, known, missing, lost, changed, applied, restarted, failed
vars == <<cursor, inflight, old, probe, known, missing, lost, changed, applied, restarted, failed>>

\* pool_service/retention.rs:82-107: cached entries skip full reads; an
\* expired local row no longer exists. Missing is a probe hint, not expiry.
Absent == lost \ changed
Targets == Jobs \ (known \cup missing \cup inflight \cup (applied \cap {4}))
Rank(i) == IF i > cursor THEN i ELSE i + 4
First == {i \in Targets : Cardinality({j \in Targets : Rank(j) < Rank(i)})
                           + Cardinality(inflight) < Batch}
Last == CHOOSE i \in First : \A j \in First : Rank(j) <= Rank(i)

Init == /\ cursor = 0 /\ inflight = {} /\ old = {} /\ probe = {0}
        /\ known = {2,3,4} /\ missing = {} /\ lost \in {{2}, {2,3,4}}
        /\ changed = {} /\ applied = {}
        /\ restarted = FALSE /\ failed = FALSE

\* Require an actual miss before restoration in the rebuild case. No fairness
\* assumption can substitute for the manager discovering the initial loss.
Publish(i) == /\ i \notin changed /\ (i \notin lost \/ i \in missing)
              /\ changed' = changed \cup {i}
              /\ UNCHANGED <<cursor,inflight,old,probe,known,missing,lost,applied,restarted,failed>>

\* runner_service/operations.rs:489-510, attempt_db.rs:545-567. Returning at
\* the same stamp does not change a positive version, but invalidates a miss.
\* A published marker invalidates either hint, even without a database.
Different == (known \cap (Absent \cup ((changed \ applied) \ (lost \cap {3}))))
             \cup (missing \ Absent)

\* pool_service.rs:547-579 and retention.rs:30-64. One outstanding retain
\* per host; each tried ID advances the cursor, even a synchronous error (1).
Poll == LET sent == First \ {1} IN
        /\ probe' = IF probe = {0} THEN Different ELSE probe
        /\ cursor' = IF First = {} THEN cursor ELSE Last
        /\ inflight' = inflight \cup sent
        /\ old' = old \cup ((sent \cap Healthy) \ (changed \cup lost))
        /\ UNCHANGED <<known,missing,lost,changed,applied,restarted,failed>>

\* observation.rs:45-62. A delayed retain reply can only invalidate.
Invalidate == /\ probe # {0} /\ probe' = {0}
              /\ known' = known \ probe /\ missing' = missing \ probe
              /\ UNCHANGED <<cursor,inflight,old,lost,changed,applied,restarted,failed>>

\* observation.rs:287-358. Only an explicit miss installs a negative hint.
\* One transient failure of any recovery leaves it eligible for another try.
Complete(i) ==
    /\ i \in inflight
    /\ inflight' = inflight \ {i} /\ old' = old \ {i}
    /\ \/ /\ ~failed /\ failed' = TRUE
          /\ UNCHANGED <<known,missing,applied>>
       \/ /\ i \in Absent /\ missing' = missing \cup {i}
          /\ UNCHANGED <<known,applied,failed>>
       \/ /\ i \notin Absent
          /\ applied' = IF i \in old THEN applied ELSE applied \cup {i}
          /\ known' = IF i = 4 /\ i \notin old THEN known ELSE known \cup {i}
          /\ UNCHANGED <<missing,failed>>
    /\ UNCHANGED <<cursor,probe,lost,changed,restarted>>

\* core/manager.rs:369. Restart loses tasks, cursor and stamps, not local data.
Restart == /\ ~restarted /\ restarted' = TRUE /\ cursor' = 0 /\ probe' = {0}
           /\ known' = {} /\ missing' = {} /\ inflight' = {} /\ old' = {}
           /\ UNCHANGED <<applied,lost,changed,failed>>

Next == Poll \/ Invalidate \/ Restart \/ (\E i \in Healthy : Publish(i))
        \/ (\E i \in Jobs : Complete(i))
\* The timer continues, calls finish and enabled changes eventually occur.
\* No fairness on choosing a job: progress must follow from rotation alone.
Spec == Init /\ [][Next]_vars /\ WF_vars(Poll) /\ WF_vars(Invalidate)
        /\ (\A i \in Jobs : WF_vars(Complete(i)))
        /\ (\A i \in Healthy : WF_vars(Publish(i)))

Safety == /\ cursor \in 0..4 /\ Cardinality(inflight) <= Batch
          /\ inflight \subseteq {2,3,4} /\ old \subseteq (inflight \cap Healthy)
          /\ missing \subseteq lost /\ known \cap missing = {}
          /\ (known \cup missing) \cap inflight = {} /\ applied \subseteq changed
          /\ 4 \in applied => 4 \notin (known \cup missing \cup inflight)
          /\ 3 \in applied => 3 \notin old
Converged == applied = Healthy /\ known = {3} /\ missing = {2} /\ inflight = {}
Progress == <>[]Converged /\ []<>(probe # {0})
NeverLate == old \cap changed = {}
NeverRecovered == ~(lost = {2,3,4} /\ restarted /\ failed /\ Converged)
=======================================================================
