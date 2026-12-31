# CI on a shared host

## Why

Issue [#44](https://github.com/martynovs/wrq/issues/44) makes `just ci` the agents'
path to wrq's existing test, clippy and gate recipes, keeping compilation and tests
off the Mac while bounding their use of resources on the shared CI host.

## What Changes

Copy the checkout into a limited Linux container on the configured Docker host, keep full logs locally,
and print the same compact step report. The owner keeps local recipes.

The recipe container reaches rootless Podman through its socket only for tests
and the gate. Every recipe also has an independent cleanup owner with the socket.
CI labels identify sibling test resources for cleanup. This changes
neither deployment nor acceptance check 4 of #33.
