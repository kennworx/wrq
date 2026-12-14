## Context

The four long-lived wrq-built image components carry `wrq.managed`, `wrq.version` and `wrq.image.content`. Retagging can attach several versions to one image id without changing its immutable labels. Tenant images are not wrq's; Compose-built job images already have job-scoped retention.

## Decisions

The planner consumes inspected images, their tags and labels, a version-to-needed-id map, the current and previous versions, the retention count, container use and protected names. It returns per-reference keep and remove decisions with reasons; callers own inspection, retagging, rechecking and removal. No unversioned, unmanaged or out-of-scope image is removed by this policy.

The current version is always kept, even when the requested count is zero. When the count permits, the explicit previous version is kept for rollback; remaining slots take older known versions in numeric order. A protected name or a container using an id protects all its tags. An image whose version label is kept is preserved even when no needed-id entry is available.

A needed image can still have old version tags. Recognize numeric `major.minor.patch` tags with an optional numeric `-suffix`, compare them with the current version and retain future or kept versions. Do not treat `wrq.image.content` as a stale version tag even when it has the same shape. When every reference of a needed image is stale, keep one until a replacement tag exists. Other references are preserved. A missing old version record does not prevent recognition.

## Boundaries

The planner does not itself decide the needed image set, tag images or issue removals. B2 must implement those operations safely, protect images named by host config, and retain the running version in the volume. C handles unlabelled or orphan candidates. B1's planner never removes a job-built image, including one belonging to a vanished runner.
