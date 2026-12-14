## Decisions

The scheduled Forge check requests an automatic build only after reading gate evidence for the exact commit. The build request and its tracked version are recorded in one SQLite transaction in the existing build queue. Build settlement and apply history provide terminal evidence, which the automatic policy consumes once.

Prepare an apply off the coordinator loop. The existing apply path checks quiescence again on the loop before publishing the durable switch intent. Manual apply and the hold control take precedence. A schema-changing version remains staged and is reported as waiting for a person.
