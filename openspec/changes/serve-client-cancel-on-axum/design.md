# Design

Use the generated operation mount and codec on both listeners. The private listener reserves a cancel permit without waiting, caps the body before generated validation, and carries the peer address into the existing tick inbox. The tick runs the same coordinator command and authorization as the legacy listener, holding the permit until the operation settles even if the reply receiver is dropped.

An admission refusal is retryable. Losing an accepted reply is not a refusal: the client must check the job, and the service does not replay or reroute the command.
