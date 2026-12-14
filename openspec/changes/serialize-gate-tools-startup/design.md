## Design

Gate and runner-version startup use the installer's guarded mise path on the same shared lock as Rust verification. Mise activation, its environment capture and restoration of entries finish before the lock is released. The command runs with the captured environment, outside the lock. Activation cannot auto-install. The gate runs TypeSpec directly from that environment instead of invoking mise again.

The gate uses the activation script from its job tree so it works before the generic image rolls out. The coordinator ships the same script and namespace definitions with the runner-version recipe, independently of the revision being built.
