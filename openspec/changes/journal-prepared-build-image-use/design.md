## Design

The combined runner shares its existing journal with the build executor. Only the thread executing a new generation reserves a scope, after preflight and before spawning the build client; no admission guard is held there. Use the same durable overflow marker as Compose.

Only the existing terminal engine evidence, or certainty the client never launched, lets a generation fold its scope into the cutoff. In particular, an uncontained client's successful exit is not terminal evidence. A failed cutoff update rolls back the scope removal. An output ID can confirm settlement without identifying any consumed images.
