## Decision

Exclude `wrq.component=ci-task` from Forgejo CI log capture, not from observation, resource control or cleanup. Forgejo may remove these containers before its one-job exits, so changing wrq teardown order cannot protect their Docker logs. Keep the existing bounded final drain and save of the one-job log before wrq removes its container. Leave Forgejo runner logging configuration and the workflow output it reports to Forgejo unchanged.
