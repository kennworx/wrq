## Context

The update API already checks Forgejo, builds the runner as a Job, and schedules an explicit apply. Version history is durable. The page must not infer publication from a passed Job.

## Decisions

- Poll the existing status and the exact requested version's progress. Link to the build Job's normal log, not its image build log.
- Send the shown commit as `expected_commit`. The server still rechecks the branch head and gate and refuses a mismatch before requesting a build. This field is not a verification override.
- Reuse explicit apply by version. Only a staged reply with a known unchanged schema can trigger automatic apply from the button flow. Schema change is unknown until the built manifest is available. If the page is left before apply, the build continues; on returning, a staged version for the checked head can be applied explicitly.
- A newly checked head takes precedence over an older staged build from this tab. Use the latest completed build by finish time for the failure panel, independently of apply and rollback history. Use the current Job snapshot for log-link availability.
- Display `autoupdate` as read-only, off until the separate policy change provides the configured value.
