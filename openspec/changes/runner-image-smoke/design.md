## Context

The normal gate has no daemon socket and does not build the runner's release artifact.

## Decisions

- Stage the committed tree with Git and submit it through wrq. Read the pinned bases from the same commit.
- Use wrq's Compose build path with the existing runner Dockerfile and no build cache. wrq records build diagnostics, cleans the Compose resources and applies the prepared image policy to the final image.
- Mark the web and release build stages with the job's build ID. Leave stage images out of the managed dangling-image sweep; after the build settles, an operator can re-inspect any retained stage by ID and remove it without force.
- Start only the checks in the resulting image, without a socket, runner volumes or deploy tags.

## Risks / Trade-offs

The full build can be expensive and requires the pinned bases and build dependencies to be reachable. It is never run by default.
