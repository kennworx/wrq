## Design

After container cleanup, queue the immutable IDs in the exact settled claim. The existing runner image task processes due IDs after the grace without listing the engine's images. It checks container use, re-inspects the ID and uses the sweep reservation and non-forced delete. Interrupted or skipped work falls back to periodic sweep policy; no job outcome depends on deletion.
