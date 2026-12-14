## 1. Scratch volume lifecycle

- [x] Wire the configured host path to the runner.
- [x] Prepare disposable volume directories before Compose creation and release them at teardown.
- [x] Preserve external volumes, persistent volumes and the job opt-out.
- [x] Test normal completion, cancellation and failed start.
