## ADDED Requirements

### Requirement: Record the Forgejo run's actor and event

During source resolution, the coordinator SHALL record the workflow trigger event from the matching Forgejo run, falling back to the webhook event only if the workflow trigger is not available, and the login of its original authenticated trigger user when established. It SHALL reuse the cached run metadata and SHALL NOT derive the actor from Git or the workflow payload. It SHALL leave the actor absent for a scheduled run or when Forgejo does not establish a trigger user. `wrq status` and the job page SHALL show the actor and event, indicating unverified actor and unknown event when absent. The recorded values SHALL NOT affect placement or admission.

#### Scenario: A push has a different commit author

- **WHEN** Forgejo attributes a matching push run to a trigger user other than the commit author
- **THEN** the job records the trigger user's login and the push event

#### Scenario: A waiting job finishes before its trigger is resolved

- **WHEN** a newly placed job ends with run metadata still pending
- **THEN** the coordinator applies cached run metadata or makes one final lookup without delaying admission

#### Scenario: Forgejo does not establish a trigger user

- **WHEN** a run is scheduled or its run metadata provides no authenticated trigger user
- **THEN** the job shows the event if known and the actor as unverified
- **AND** a scheduled run shows `schedule` even if the webhook that registered it was `push`
- **AND** the job is not refused for lack of a verified actor
