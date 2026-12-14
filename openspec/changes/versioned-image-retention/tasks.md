## 1. Pure policy (B1)

- [x] Test retained and old versions, unmanaged, unversioned, job-built, in-use and protected images, and the retention count.
- [x] Plan decisions per reference without removing the last reference of an image needed by a retained version.
- [x] Recognize stale version tags after old records disappear, keeping content tags and future version tags.

## 2. Integration (B2)

- [ ] Inspect images and container use, retag needed images, and execute or preview the plan with per-removal diagnostics.
- [ ] Wire the CLI, deploy and runner version switch; configure version retention and prune old volume versions safely.

## 3. Orphans (C)

- [ ] List unlabelled and orphan images for explicit owner review.
