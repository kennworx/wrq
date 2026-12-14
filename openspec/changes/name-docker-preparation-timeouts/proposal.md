## Why

A job can end with only “still running after 10s”, leaving the failed preparation call unknown.

## What Changes

Name the operation and existing bound, and retry only idempotent Docker preparation calls once.

## Capabilities

- Modify `container-runner`: record the retry in the runner journal and keep the named error in the existing job outcome.
