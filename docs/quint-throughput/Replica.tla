---------------------------- MODULE Replica ----------------------------
\* The model of `replica.qnt`, written by hand: records with a `type` field for the messages,
\* a function for the replicas, sequences for the logs. Both find the same distinct states.
EXTENDS Integers, Sequences, FiniteSets

Nodes == 0..2
Quorum == 2
MaxView == 2
MaxEnt == 2
MaxLost == 1

VARIABLES rep, msgs, nent, nlost
vars == <<rep, msgs, nent, nlost>>

Primary(v) == v % 3

Init ==
  /\ rep = [n \in Nodes |-> [view |-> 0, status |-> "Normal", log |-> <<>>]]
  /\ msgs = {}
  /\ nent = 0
  /\ nlost = 0

ClientAppend(n) ==
  LET r == rep[n] IN
  /\ r.status = "Normal"
  /\ Primary(r.view) = n
  /\ nent < MaxEnt
  /\ rep' = [rep EXCEPT ![n].log = Append(@, nent)]
  /\ msgs' = msgs \cup {[type |-> "Entry", src |-> n, view |-> r.view, entry |-> nent]}
  /\ nent' = nent + 1
  /\ UNCHANGED nlost

Timeout(n) ==
  LET r == rep[n]
      v == r.view + 1
  IN
  /\ v <= MaxView
  /\ rep' = [rep EXCEPT ![n] = [view |-> v, status |-> "Changing", log |-> r.log]]
  /\ msgs' = msgs \cup {[type |-> "StartView", src |-> n, view |-> v],
                        [type |-> "DoView", src |-> n, view |-> v, log |-> r.log]}
  /\ UNCHANGED <<nent, nlost>>

StartNewView(n) ==
  LET r == rep[n]
      ds == {m \in msgs : m.type = "DoView" /\ m.view = r.view}
      longest == CHOOSE l \in {Len(d.log) : d \in ds} : \A d \in ds : Len(d.log) <= l
      from == CHOOSE s \in {d.src : d \in ds} :
                /\ \E d \in ds : d.src = s /\ Len(d.log) = longest
                /\ \A d \in ds : Len(d.log) = longest => s <= d.src
      best == (CHOOSE d \in ds : d.src = from).log
  IN
  /\ r.status = "Changing"
  /\ Primary(r.view) = n
  /\ Cardinality(ds) >= Quorum
  /\ rep' = [rep EXCEPT ![n] = [view |-> r.view, status |-> "Normal", log |-> best]]
  /\ msgs' = msgs \cup {[type |-> "NewView", src |-> n, view |-> r.view, log |-> best]}
  /\ UNCHANGED <<nent, nlost>>

Receive(n, m) ==
  LET r == rep[n] IN
  \/ /\ m.type = "Entry"
     /\ m.src # n
     /\ r.status = "Normal"
     /\ r.view = m.view
     /\ \A i \in DOMAIN r.log : r.log[i] # m.entry
     /\ rep' = [rep EXCEPT ![n].log = Append(@, m.entry)]
     /\ UNCHANGED <<msgs, nent, nlost>>
  \/ /\ m.type = "StartView"
     /\ m.view > r.view
     /\ rep' = [rep EXCEPT ![n] = [view |-> m.view, status |-> "Changing", log |-> r.log]]
     /\ msgs' = msgs \cup {[type |-> "DoView", src |-> n, view |-> m.view, log |-> r.log]}
     /\ UNCHANGED <<nent, nlost>>
  \/ /\ m.type = "NewView"
     /\ m.src # n
     /\ m.view >= r.view
     /\ ~(m.view = r.view /\ r.status = "Normal")
     /\ rep' = [rep EXCEPT ![n] = [view |-> m.view, status |-> "Normal", log |-> m.log]]
     /\ UNCHANGED <<msgs, nent, nlost>>

Lose ==
  /\ nlost < MaxLost
  /\ \E m \in msgs : msgs' = msgs \ {m}
  /\ nlost' = nlost + 1
  /\ UNCHANGED <<rep, nent>>

Next ==
  \/ Lose
  \/ \E n \in Nodes :
       \/ ClientAppend(n)
       \/ Timeout(n)
       \/ StartNewView(n)
       \/ \E m \in msgs : Receive(n, m)

Spec == Init /\ [][Next]_vars

NoDuplicates ==
  \A n \in Nodes : \A i, j \in DOMAIN rep[n].log : i # j => rep[n].log[i] # rep[n].log[j]
ViewBounded == \A n \in Nodes : rep[n].view <= MaxView
=============================================================================
