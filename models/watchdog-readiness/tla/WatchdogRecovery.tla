---------------------- MODULE WatchdogRecovery ----------------------
EXTENDS Naturals

\* Liveness after disruption of an already granted attempt. Unlike the
\* placement-lease model we allow the enforcer itself to miss the deadline.
\* One storage incident and one crash, in either order; the runner never
\* has to recover. The old durable record survives on the original volume.
VARIABLES store, service, phase, container, work, rebuilt, crashed, retry
vars == <<store, service, phase, container, work, rebuilt, crashed, retry>>

Init == /\ store = "original" /\ service = "ready"
        /\ phase = "live" /\ container = "running" /\ work = "idle"
        /\ rebuilt = FALSE /\ crashed = FALSE /\ retry = FALSE

\* A replacement has either no binding or another runner's binding. Neither
\* exposes the grant. Assume the original binding stays with the original data.
Rebuild == /\ ~rebuilt /\ rebuilt' = TRUE /\ store' \in {"missing", "empty", "foreign"}
           /\ service' = "down" /\ work' = "idle"
           /\ UNCHANGED <<phase,container,crashed,retry>>
Crash == /\ ~crashed /\ service # "down" /\ crashed' = TRUE
         /\ service' = "down" /\ work' = "idle"
         /\ UNCHANGED <<store,phase,container,rebuilt,retry>>

\* core/placement_expiry.rs:73-113,143-168. An announcement error does not
\* exit or retry announce. Scans continue. A lock is lost on process death.
Start == /\ service = "down" /\ service' = "starting"
         /\ UNCHANGED <<store,phase,container,work,rebuilt,crashed,retry>>
Announce == /\ service = "starting"
            /\ \/ /\ ~retry /\ service' = "blind" /\ retry' = TRUE
               \/ /\ service' = CASE store \in {"missing", "empty"} -> "blind"
                                  [] store = "foreign" -> "wrongOwner"
                                  [] OTHER -> "ready"
                  /\ UNCHANGED retry
            /\ UNCHANGED <<store,phase,container,work,rebuilt,crashed>>
Mkdir == /\ store = "missing" /\ store' = "empty"
         /\ UNCHANGED <<service,phase,container,work,rebuilt,crashed,retry>>

\* Operator action, NOT automatic in Rust: restore the original state
\* with the right engine and executable, and restart to bind that mount.
Repair == /\ store # "original" \/ service = "blind"
          /\ store' = "original"
          /\ service' = "down" /\ work' = "idle"
          /\ UNCHANGED <<phase,container,rebuilt,crashed,retry>>

\* core/placement_expiry.rs:132-134,191-213. No further renewal. The
\* settlement branch is a previously verified stop with its own deadline.
Settle == /\ phase = "live" /\ phase' = "settling"
          /\ store = "original" /\ container' = "stopped"
          /\ UNCHANGED <<service,store,work,rebuilt,crashed,retry>>
Expire == /\ phase \in {"live", "settling"} /\ phase' = "due"
          /\ UNCHANGED <<service,store,container,work,rebuilt,crashed,retry>>
Scan == /\ store = "original" /\ service \in {"ready", "blind"}
        /\ phase \in {"due", "sealed"} /\ work = "idle" /\ work' = "checking"
        /\ UNCHANGED <<service,store,phase,container,rebuilt,crashed,retry>>

\* core/placement_expiry.rs:227-281,524-549. Seal under the sibling lock;
\* engine work and the durable proof are separate crash boundaries. A
\* failed lock/engine call never publishes proof and permits another scan.
Seal == /\ work = "checking" /\ phase' = "sealed" /\ work' = "removing"
        /\ UNCHANGED <<store,service,container,rebuilt,crashed,retry>>
Remove == /\ work = "removing" /\ container' = "absent" /\ work' = "absent"
          /\ UNCHANGED <<store,service,phase,rebuilt,crashed,retry>>
Record == /\ work = "absent" /\ phase' = "verified" /\ work' = "idle"
          /\ UNCHANGED <<store,service,container,rebuilt,crashed,retry>>
Failure == /\ ~retry /\ work # "idle" /\ retry' = TRUE /\ work' = "idle"
           /\ UNCHANGED <<store,service,phase,container,rebuilt,crashed>>

Done == store = "original" /\ service = "ready" /\ phase = "verified"
Next == Rebuild \/ Crash \/ Start \/ Announce \/ Mkdir \/ Repair \/ Settle \/ Expire
        \/ Scan \/ Seal \/ Remove \/ Record \/ Failure \/ (Done /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars /\ WF_vars(Repair) /\ WF_vars(Start)
        /\ WF_vars(Announce) /\ WF_vars(Expire) /\ WF_vars(Scan)
        /\ WF_vars(Seal) /\ WF_vars(Remove) /\ WF_vars(Record)
Safety == /\ work # "idle" => (store = "original" /\ service \in {"ready", "blind"})
          /\ work \in {"removing", "absent"} => phase = "sealed"
          /\ (work = "absent" \/ phase = "verified") => container = "absent"
          /\ service = "ready" => store = "original"
          /\ service = "wrongOwner" => store = "foreign"
Recovery == <>[]Done
NeverBlind == ~(service = "blind" /\ store = "empty" /\ phase = "due" /\ container = "running" /\ ~retry)
NeverForeign == ~(service = "wrongOwner" /\ phase = "due" /\ container = "running" /\ ~retry)
NeverInterrupted == ~(crashed /\ service = "down" /\ ~rebuilt /\ container = "absent" /\ phase = "sealed" /\ ~retry)
NeverRecovered == ~(Done /\ rebuilt /\ crashed /\ retry)
======================================================================
