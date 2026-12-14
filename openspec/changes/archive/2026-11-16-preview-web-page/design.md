## Context

The HTTP tests already build a fixture store with mixed job states and a long log.

## Goals / Non-Goals

Preview the page with the real HTTP handlers without starting a runner. Do not change the page or connect to a real queue.

## Decisions

Use a separate fixture executable and the existing HTTP polling interface. Build the page and executable in local Docker, and run a browser container in the same network namespace. Remove the containers and their disposable store on exit.

## Risks / Trade-offs

The first build downloads container images and dependencies; subsequent runs can reuse Docker's build cache.
