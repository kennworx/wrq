---- MODULE ForgeClaim ----
EXTENDS FiniteSets, Naturals

\* Liveness projection of forge-claim.qnt: one permanently eligible waiting
\* handle (no competing arrivals), two sites with independent capacity and faults.
\* Exact-handle queue/start is split; an ephemeral runner instead registers
\* directly on capacity because the sole matching task passes the pre-check.
\* A stale omission can clear a positive sighting, but not revoke a queued
\* admission while it is still waiting (the handle-suppression case is excluded).
CONSTANT Sites
VARIABLES owner, phase, up, linked, room, seen, allowed, mode
vars == <<owner, phase, up, linked, room, seen, allowed, mode>>

Init == /\ owner = {}
        /\ phase = [s \in Sites |-> "idle"]
        /\ up = Sites /\ linked = Sites /\ seen = {}
        /\ room \in SUBSET Sites
        /\ allowed \in (SUBSET Sites) \ {{}}
        /\ mode \in {"targeted", "ephemeral"}

Online(s) == s \in up \cap linked
Eligible(s) == Online(s) /\ s \in room \cap allowed
Poll(s) == /\ Online(s)
           /\ seen' = IF owner = {} THEN seen \cup {s} ELSE seen \ {s}
           /\ UNCHANGED <<owner, phase, up, linked, room, allowed, mode>>
StaleOmit(s) == /\ Online(s) /\ s \in seen
                /\ seen' = seen \ {s}
                /\ UNCHANGED <<owner, phase, up, linked, room, allowed, mode>>
Admit(s) == /\ Online(s) /\ s \in allowed \cap seen /\ phase[s] = "idle"
            /\ mode = "targeted" \/ s \in room
            /\ phase' = [phase EXCEPT ![s] = IF mode = "targeted" THEN "queued" ELSE "ready"]
            /\ UNCHANGED <<owner, up, linked, room, seen, allowed, mode>>
Start(s) == /\ Eligible(s) /\ phase[s] = "queued"
            /\ phase' = [phase EXCEPT ![s] = "ready"]
            /\ UNCHANGED <<owner, up, linked, room, seen, allowed, mode>>
Claim(s) == /\ Online(s) /\ phase[s] = "ready" /\ owner = {}
            /\ owner' = {s} /\ phase' = [phase EXCEPT ![s] = "won"]
            /\ UNCHANGED <<up, linked, room, seen, allowed, mode>>
Lose(s) == /\ Online(s) /\ owner # {} /\ phase[s] \in {"queued", "ready"}
           /\ phase' = [phase EXCEPT ![s] = "cancelled"]
           /\ UNCHANGED <<owner, up, linked, room, seen, allowed, mode>>
Withdraw(s) == /\ s \in up /\ mode = "ephemeral" /\ phase[s] = "ready"
               /\ phase' = [phase EXCEPT ![s] = "cancelled"]
               /\ UNCHANGED <<owner, up, linked, room, seen, allowed, mode>>
Cleanup(s) == /\ s \in up /\ phase[s] = "cancelled"
              /\ phase' = [phase EXCEPT ![s] = IF owner = {} THEN "idle" ELSE "clean"]
              /\ UNCHANGED <<owner, up, linked, room, seen, allowed, mode>>
Faults(s) == /\ up' \in {up, up \cup {s}, up \ {s}}
             /\ linked' \in {linked, linked \cup {s}, linked \ {s}}
             /\ room' \in {room, room \cup {s}, room \ {s}}
             /\ seen' = IF s \notin up THEN seen \ {s} ELSE seen
             /\ UNCHANGED <<owner, phase, allowed, mode>>

Next == \E s \in Sites:
          Poll(s) \/ StaleOmit(s) \/ Admit(s) \/ Start(s) \/ Claim(s)
          \/ Lose(s) \/ Withdraw(s) \/ Cleanup(s) \/ Faults(s)

\* Admit and claim need strong fairness: stale omissions and withdrawals
\* can each make one of these actions only intermittently enabled.
Fair == \A s \in Sites:
          /\ WF_vars(Poll(s)) /\ SF_vars(Admit(s)) /\ WF_vars(Start(s)) /\ SF_vars(Claim(s))
          /\ WF_vars(Lose(s)) /\ WF_vars(Cleanup(s))
Spec == Init /\ [][Next]_vars /\ Fair

\* An eligible site eventually stays available long enough to make progress.
\* A loser only needs its own connection for refusal and its mgr for cleanup.
EventuallyClaimed == (\E s \in Sites: <>[]Eligible(s)) => <>(owner # {})
LoserCleaned == \A s \in Sites:
    (<>[]Online(s)) => ((owner # {} /\ phase[s] \in {"queued", "ready", "cancelled"})
                          ~> (phase[s] = "clean"))
OneOwner == Cardinality(owner) <= 1 /\ owner \subseteq allowed
====
