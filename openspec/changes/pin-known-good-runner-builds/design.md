## Decisions

The binary advertises `retention_pins` in the existing `version --check` reply. An absent field means no support. The launcher leaves ordinary selection unchanged without pins; with pins or unreadable history, it skips volume binaries that cannot demonstrate support. The image remains eligible. The launcher still passes the same variables to supervised children. No rollback records or failure markers are repurposed.

The launcher and build pruner use the same `good` list in `startup-fallback.json`. The launcher owns its atomic publication; the daily pruner only reads it. A missing history or an explicit empty `good` array means no pins. A present history with a missing or duplicate `good` field, malformed content, or a read error prevents build deletion for that pass. Reload, apply, and manual rollback under a supervising launcher always require a pin-aware destination, even if the list is empty. The launcher may publish the first pin after authorization and before exec, so another snapshot cannot fence publication. An unsupervised live switch requires a pin-aware target when history cannot establish that there are no pins. Existing running, launcher, newest, rollback, and failed/staged-build protection stays in force.

## Rollout

A legacy predecessor cannot be a known-good fallback target. A pin-aware volume build must qualify under the fallback-capable launcher and appear in `good` before a later deploy can fall back to it.
