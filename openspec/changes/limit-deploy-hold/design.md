## Design
The coordinator persists and expires the hold independently of the deploy client. Deploy rechecks ownership and drain when requesting the switch and releases only its own hold.

The copy writes a `failed` marker containing the deploy hold identity before atomically moving
into `versions/`. Existing startup and ordinary reload selectors already skip that marker. Only a
request for the exact candidate and its still-held, drained queue can plan the switch; the marker
stays through config persistence and handover publication and is removed at exec. Recheck the
deadline after validating the version and host config, before committing to the switch. An abandoned
candidate cannot become eligible just because the timed hold expired.
