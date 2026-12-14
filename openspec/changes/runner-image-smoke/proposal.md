## Why

The web gate checks the runner's UI recipe, but cannot prove that the actual pinned runner image builds or that its runtime artifacts work.

## What Changes

- Add an opt-in queued image build and runtime smoke check with no deploy.
- Keep the ordinary gate independent of this image build.

## Capabilities

### Modified Capabilities

- `runner-deployment`: Offer a queued pre-deploy image check.

## Impact

Adds a `just` recipe and Compose job. No runner or generic job image rollout is required.
