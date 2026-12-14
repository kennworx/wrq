## Why

A `.runner`-shaped registration without `labels` (the owner's secret: the labels are wrq's config, not part of it) made the one-job declare no labels, so Forgejo handed it no task ("no task received", #437). Run in the pinned image (`code.forgejo.org/forgejo/runner:13.2.0`), `one-job` declares the labels of `runner.labels` in its config or of its connection, and none of the `.runner` file, even when the file has some.

## What Changes

- For a `.runner` registration the generated config sets `runner.labels` to the registration's own labels, else wrq's (`<label>:docker://<job_image>` for the `job_label` and each `cpu-N`, `mem-N`). The file is still copied as `/data/.runner`; the config gets no connection and no token.
- A connections registration that has `labels` of its own keeps them; without them it gets wrq's, as before.

## Capabilities

### Modified Capabilities

- `forgejo-ci-job`: the labels a one-job announces.

## Impact

`wrq-coordinator` (`forgejo_registration`, `forgejo`, `forgejo_job`, `forgejo_ci`).
