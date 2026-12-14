## ADDED Requirements
### Requirement: The kinds of a pause
A paused job's outcome SHALL carry a kind and the text that names the cap or checkpoint. The kind SHALL be `requested` for the owner's pause (`wrq tla pause` or the page), `cap` for a stop at the running-time cap of the job's size, `interrupted` for a pause by a runner stop or a host restart, and `resume_failed` for a resume that stopped before a checkpoint. When a pause request and the cap both come before the checkpoint, the stop SHALL carry the kind of the one that came first. Every kind SHALL exit 75.

A stored outcome that holds only the text SHALL read as `requested` when the text begins `paused on request`, `resume_failed` when it begins `after resume failed`, `interrupted` when it is the runner-stop or host-restart reason, and `cap` otherwise.

#### Scenario: Pause requested before the cap
- **WHEN** the owner pauses a run and its cap comes before the next checkpoint
- **THEN** the run stops at the checkpoint as `requested`

#### Scenario: Cap reached before the pause request
- **WHEN** a run reaches its cap and the owner then pauses it before the next checkpoint
- **THEN** the run stops at the checkpoint as `cap`

#### Scenario: A record from before kinds
- **WHEN** a stored outcome reads `{"Paused":"at its 300s cap"}`
- **THEN** it reads as a `cap` pause with that text
