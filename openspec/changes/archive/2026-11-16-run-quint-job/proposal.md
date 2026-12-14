## Why

#60 extends model-checking jobs to Quint using the pinned fork and the TLA lifecycle.

## What Changes

- Read and package Quint model-checking declarations and identify their content before submission.
- Prepare an emitted TLA directory inside a pinned offline image and run the selected checker.
- Preserve emitted files with checkpoints and settle expected results using checker property names.

## Impact

Job file, CLI packaging, coordinator admission, runner supervisor, checkpoint storage and checker image.
