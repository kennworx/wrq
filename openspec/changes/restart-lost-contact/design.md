## Decision

At startup, rebase each lost-contact job's grace timestamp to the coordinator restart time and report its full configured grace. A tick with the host still provisionally up only updates the countdown. Expiry requires both renewed host silence and the new grace deadline. A real reply clears lost contact through the existing answer path.

Do not clear lost contact on restart: a new clock is not evidence of recovery. Do not retain the old deadline: that counts time the coordinator was down. The renewed grace keeps live reservations in place longer, never releases them sooner, and gives no placements to an unanswered host. After expiry, the existing host-loss CPU hold and cleanup rules still apply.
