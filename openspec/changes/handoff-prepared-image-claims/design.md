## Decision

Only an explicit token opts into the runner handoff. Reject a supplied token with no build keys. Reinspect the scoped, runner-owned build IDs and the ID of the versioned declared base image, if present, under the claim lock. Then save the attempt and its exact token before persisting Starting. No Compose create may run until both writes succeed. Persist an unsettled marker before invoking Compose create and replace it with settled evidence only after success. A crash or failed client without that evidence leaves the claim protected.

Normal cleanup and recovery use the same path: after project resources are gone, release only the attempt's token and only if create settlement is known. No image removal or coordinator admission changes are made in this slice.
