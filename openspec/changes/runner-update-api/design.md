## Decisions

The generated HTTP router handles update commands on request threads, not on the coordinator loop. The timer shares its last result with those handlers. A marker in the state volume disables scheduled checks across restarts; it does not cancel an in-flight check or block manual requests.

Build requests use the configured repository and branch. The Forge supplies the candidate workspace's package version by commit and blob identity. The existing trusted builder verifies the checkout and the version name independently. Build progress reads the durable queue and history alongside the latest Job snapshot. Operator permissions remain those of reload; this change introduces no new authentication.
