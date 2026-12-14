## Decisions

The coordinator sends active identities with its existing retention update. The runner persists the update for startup and periodic maintenance. Locally active and accepted attempts also remain protected, unless the coordinator explicitly retires them. This keeps an older snapshot from removing a start it predates. Host labels and the orphan grace period still constrain removal.
