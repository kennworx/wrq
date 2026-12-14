## Decisions

Keep settings selection as in #1547: the coordinator reads the first host config with a Forgejo table. `registration_secret` opts just that forge into unpinned pool placement unless it configures a CA file or a non-default Docker socket path; kind, platform, policy and admission still apply. Outcome and metadata lookup use the coordinator's original named forge, not the executing host's settings.

The start retains the legacy path slot with an empty value so a build that ignores the optional reference cannot open a legacy file by mistake. The receiving runner validates the name and reads its local private registration before creating containers. Only the per-runner copy is used to prepare one-job. A coordinator polling this forge uses only its API token.
