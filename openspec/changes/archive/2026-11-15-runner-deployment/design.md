## Design

The pinned CI image supplies the Rust build and the runtime Docker CLI and Compose plugin. A classic build is capped on the configured Docker host. Recipes label their resources and refuse to replace an existing container or image. State and config volumes survive removal; the operator supplies config again on startup. The operator builds first and finishes foreground jobs before stopping, since their reconnect leases can expire during the drain. Graceful stop leaves submitted sibling jobs running for recovery.
