## Context

The CI job already provides locked Node. The runner image pins that same Node version. The compact gate report attributes contiguous blocks of output to steps.

## Goals / Non-Goals

- Catch web tests, type errors and Vite build failures before a deploy.
- Do not add a runner image build or require Docker inside the gate.

## Decisions

Import one `just web-test` recipe in the gate and copy it into the runner web stage. Run the web check concurrently and buffer its step output so the compact report still attributes failures correctly. The gate joins both checks before reporting its result.
