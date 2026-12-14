# Design

Keep 32 normal HTTP handlers and one overload responder. If all normal handlers and the responder
are occupied, leave further HTTP requests pending in the listener while the coordinator continues
admission, observation and CLI operations. Never write or implicitly drop a tiny_http request on
the coordinator loop: dropping it also attempts a response.

Expose the runner's existing marker parser as `parse_step`; the HTTP view uses its exact depth,
name, timestamp and started status when assigning a line. One retained marker claims one timeline
entry. Sort step events by timestamp with starts before completions at equal timestamps, retaining
collection order for other ties, and normalize completed states even when the start is absent.
