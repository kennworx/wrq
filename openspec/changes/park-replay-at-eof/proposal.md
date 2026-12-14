## Why

An empty replay at the end of the retained log consumes an HTTP handler until the short poll expires. Rechecking every 25 ms multiplies log reads and, off the published-job path, trips to the coordinator loop. Slow-read logs count the deliberate wait as work.

## What changes

- Wait off the ordinary HTTP handler pool, with a separate cap on replay requests.
- Wait for a matching record publication or a one-second deadline, without periodic rechecks. This also paces older clients that do not sleep.
- Report replay request counts and suppressed empty waits once per minute by peer IP, not source port. Do not rate-limit slow read work.

No placement, retained-log format, cursor or response changes. Part of #1658; items 1–3 of #1709.
