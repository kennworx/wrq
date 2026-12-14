## Decisions

- Read the source tree and both base image pins from the same commit, not the mutable checkout. Pass the same SHA to the image label and to Cargo at build time. Do not read OCI labels to identify an executable selected from the state volume.
- Use `-g<full sha>` in the existing manifest `version` value, as the update check already understands. Preserve the deploy timestamp for ordering and ignore the SHA when comparing numeric parts.
- Leave older volume versions intact. No provenance is inferred for an unsuffixed running version.
