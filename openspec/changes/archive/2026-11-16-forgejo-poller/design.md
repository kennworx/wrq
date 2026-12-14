## Context

Forgejo's waiting-jobs API also returns running jobs and returns JSON null when its result is empty. A handle identifies one job attempt.

## Goals / Non-Goals

Discover new waiting handles for configured repositories without exposing the API token. Scheduling recurring polls and launching jobs are later work.

## Decisions

Keep the response filter pure and let the caller own the set of seen handles. A poll pass looks up each configured repository, excluding handles already seen or returned earlier in that pass. It fails as a whole if a lookup fails. The token is read from a regular file with mode 600 before requests. The host config defaults the polling interval to two seconds.

HTTPS uses the host's native certificate store so the private Home LAN CA installed on the runner is trusted. Requests have a five-second connect, read and write timeout. The repository endpoint returns one unpaginated response for filtered waiting jobs; Forgejo also includes running jobs, which the pure filter discards.
