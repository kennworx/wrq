---- MODULE RecordlessCancel ----
\* TLA+ liveness twin of models/recordless-cancel/recordless-cancel.qnt.
\* Verifies safety invariants and TLC temporal liveness (LiveRelease) for both
\* Phase::Stopping recordless runner-cancel and Ended + host_lost_cpu_hold
\* recovery (pool_service.rs:1737-1770, 2780-2786; wrq_core::recordless_cancel).
EXTENDS Naturals

CONSTANTS FixEnabled

VARIABLES
    mgrPhase,          \* "Running" | "Stopping" | "Ended"
    hostLostHold,      \* BOOLEAN: job.host_lost_cpu_hold (pool_contact.rs:414)
    attemptStarted,    \* BOOLEAN: job.attempt.is_some()
    recordState,       \* "Present" | "Missing" | "Corrupt"
    ownedContainers,   \* 0..2
    ownedVolumes,      \* 0..1 (non-persistent)
    persistentVolumes, \* 1 (must never be removed)
    foreignContainers, \* 1 (must never be removed)
    startRefused,      \* BOOLEAN: delayed start was explicitly refused / closed
    unstartedGuarded   \* reachability witness: unstarted job refused ordinary absence

vars == <<mgrPhase, hostLostHold, attemptStarted, recordState,
          ownedContainers, ownedVolumes, persistentVolumes,
          foreignContainers, startRefused, unstartedGuarded>>

LedgerHeld == (mgrPhase # "Ended") \/ hostLostHold

Init ==
    /\ mgrPhase = "Running"
    /\ hostLostHold = FALSE
    /\ attemptStarted \in {TRUE, FALSE}
    /\ recordState = "Present"
    /\ ownedContainers = IF attemptStarted THEN 2 ELSE 0
    /\ ownedVolumes = IF attemptStarted THEN 1 ELSE 0
    /\ persistentVolumes = 1
    /\ foreignContainers = 1
    /\ startRefused = FALSE
    /\ unstartedGuarded = FALSE

\* Runner loses attempts.sqlite row (volume switch, reboot, crash).
LoseRecord ==
    /\ LedgerHeld
    /\ recordState = "Present"
    /\ recordState' = "Missing"
    /\ UNCHANGED <<mgrPhase, hostLostHold, attemptStarted, ownedContainers,
                   ownedVolumes, persistentVolumes, foreignContainers,
                   startRefused, unstartedGuarded>>

\* Operator cancels a running job (coordinator.rs:cancel -> Phase::Stopping).
RequestCancel ==
    /\ mgrPhase = "Running"
    /\ mgrPhase' = "Stopping"
    /\ UNCHANGED <<hostLostHold, attemptStarted, recordState, ownedContainers,
                   ownedVolumes, persistentVolumes, foreignContainers,
                   startRefused, unstartedGuarded>>

\* Host silent past grace -> Phase::Ended + host_lost_cpu_hold = TRUE (pool_contact.rs:412-445).
HostLostExpire ==
    /\ mgrPhase \in {"Running", "Stopping"}
    /\ mgrPhase' = "Ended"
    /\ hostLostHold' = TRUE
    /\ UNCHANGED <<attemptStarted, recordState, ownedContainers, ownedVolumes,
                   persistentVolumes, foreignContainers, startRefused, unstartedGuarded>>

\* Normal runner-cancel / runner-recover when record is Present.
SettlePresent ==
    /\ (mgrPhase = "Stopping" \/ hostLostHold)
    /\ recordState = "Present"
    /\ ownedContainers' = 0
    /\ ownedVolumes' = 0
    /\ mgrPhase' = "Ended"
    /\ hostLostHold' = FALSE
    /\ UNCHANGED <<attemptStarted, recordState, persistentVolumes,
                   foreignContainers, startRefused, unstartedGuarded>>

\* Recordless runner-cancel in Phase::Stopping (runner_service.rs:2365 + lifecycle.rs:1443).
\* For an unstarted job (~attemptStarted), manager waits for startRefused (pool_service.rs:1824-1827).
CancelRecordlessStopping ==
    /\ mgrPhase = "Stopping"
    /\ recordState = "Missing"
    /\ (attemptStarted \/ startRefused)
    /\ ownedContainers' = 0
    /\ ownedVolumes' = 0
    /\ mgrPhase' = "Ended"
    /\ hostLostHold' = FALSE
    /\ UNCHANGED <<attemptStarted, recordState, persistentVolumes,
                   foreignContainers, startRefused, unstartedGuarded>>

\* Manager settles Ended + host_lost_cpu_hold when record is Missing.
\* Pre-fix (FixEnabled = FALSE): settle_ended_host_lost requires startRefused even when
\*   attemptStarted = TRUE, livelocking host_lost_cpu_hold permanently.
\* Fixed (FixEnabled = TRUE): escalates to runner-cancel and releases on proven absence
\*   when attemptStarted = TRUE; still requires startRefused when ~attemptStarted.
RecoverRecordlessHostLost ==
    /\ mgrPhase = "Ended"
    /\ hostLostHold = TRUE
    /\ recordState = "Missing"
    /\ IF FixEnabled /\ attemptStarted
       THEN /\ ownedContainers' = 0
            /\ ownedVolumes' = 0
            /\ hostLostHold' = FALSE
            /\ UNCHANGED <<mgrPhase, attemptStarted, recordState, persistentVolumes,
                           foreignContainers, startRefused, unstartedGuarded>>
       ELSE IF startRefused /\ ownedContainers = 0 /\ ownedVolumes = 0
            THEN /\ hostLostHold' = FALSE
                 /\ UNCHANGED <<mgrPhase, attemptStarted, recordState, ownedContainers,
                                ownedVolumes, persistentVolumes, foreignContainers,
                                startRefused, unstartedGuarded>>
            ELSE /\ unstartedGuarded' = (unstartedGuarded \/ ~attemptStarted)
                 /\ UNCHANGED <<mgrPhase, hostLostHold, attemptStarted, recordState,
                                ownedContainers, ownedVolumes, persistentVolumes,
                                foreignContainers, startRefused>>

\* Unstarted job receives explicit start refusal / model_never_started proof.
ReceiveStartRefusal ==
    /\ (mgrPhase = "Stopping" \/ hostLostHold)
    /\ ~attemptStarted
    /\ ~startRefused
    /\ startRefused' = TRUE
    /\ UNCHANGED <<mgrPhase, hostLostHold, attemptStarted, recordState,
                   ownedContainers, ownedVolumes, persistentVolumes,
                   foreignContainers, unstartedGuarded>>

Done ==
    /\ ~LedgerHeld
    /\ UNCHANGED vars

Next ==
    \/ LoseRecord
    \/ RequestCancel
    \/ HostLostExpire
    \/ SettlePresent
    \/ CancelRecordlessStopping
    \/ RecoverRecordlessHostLost
    \/ ReceiveStartRefusal
    \/ Done

\* Weak fairness on reactive recovery/cancel steps (not fault injection).
Fairness ==
    /\ WF_vars(SettlePresent)
    /\ WF_vars(CancelRecordlessStopping)
    /\ WF_vars(RecoverRecordlessHostLost)
    /\ WF_vars(ReceiveStartRefusal)

Spec == Init /\ [][Next]_vars /\ Fairness

\* ---- Safety invariants ----

InvNoPrematureRelease ==
    ~LedgerHeld => (ownedContainers = 0 /\ ownedVolumes = 0)

InvPersistentPreserved ==
    persistentVolumes = 1

InvForeignPreserved ==
    foreignContainers = 1

InvUnstartedNeedsRefusal ==
    (~attemptStarted /\ recordState = "Missing" /\ ~LedgerHeld) => startRefused

InvSafety ==
    /\ InvNoPrematureRelease
    /\ InvPersistentPreserved
    /\ InvForeignPreserved
    /\ InvUnstartedNeedsRefusal

\* ---- Temporal liveness ----
LiveRelease ==
    []((mgrPhase = "Stopping" \/ hostLostHold) => <>(~LedgerHeld))

\* ---- Reachability witnesses ----
NeverHostLostRecordlessSettled ==
    ~(mgrPhase = "Ended" /\ ~hostLostHold /\ attemptStarted /\ recordState = "Missing")

NeverUnstartedGuarded ==
    ~unstartedGuarded
====
