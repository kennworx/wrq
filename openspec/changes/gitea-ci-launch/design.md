## Decisions

Use the ascending first queued page to rule out a lower-ID eligible queued job; later offset pages can omit one during churn. Check again at start. Gitea 28.4.0 assigns by `(updated, id)` but the job list only sorts by `id`; a prefix is not proof of what will be assigned. Match labels and interpret size labels using Gitea's case folding. An unseen eligible subset can keep a size label or take the existing default by omitting it. Reserve the larger value independently for CPU and memory. Only an admitted grant may launch.

The runner receives the registration token as a private copied file and uses the filtering Docker socket. The withdrawal helper accepts DELETE only when its caller supplies registration-specific no-claim evidence and has fenced new claims. Heartbeats, a silent log, and a 404 do not supply that evidence. Without proof the helper returns `Gitea runner retained, claim unknown` and does not delete the registration or release its grant.

An explicit caller can reconcile an observed `task started` record. It verifies the claimed job's labels, applies the smaller grant to current and future containers, and checks the live CPU quota before reassigning the ledger grant. A successful update response alone is not proof. No Gitea live fence, settlement, production binding, or host config key is added; future forge binding is GitHub work under #1568.
