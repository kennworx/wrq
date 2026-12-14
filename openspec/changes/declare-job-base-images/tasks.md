## 1. Declare and version

- [x] Resolve job image names and reject invalid Dockerfile inputs before enqueueing.
- [x] Fingerprint literal local inputs and Dockerfile bytes.

## 2. Build and use

- [x] Reuse the selected runner's image build phase; keep failed generations visible to their waiters.
- [x] Use the versioned image for the main service with `tools = false` and label the image.
- [x] Cover declaration, versioning, waiting, failure, retry and reuse; document the job file.
