## Context

Captured Podman 5.4.2 responses include a 29-byte plain stdout frame. Its 26-byte timestamp
prefix is `2026-11-15T14:16:44+03:00 `, shorter than Docker's 31 bytes. HTTP headers and the
eight-byte multiplexing header are valid. Longer frames also lose job bytes under the old
fixed-prefix assumption. The runner explicitly disables TTYs, so raw TTY streams do not apply.

## Decisions

Read the prefix through its space delimiter within the declared frame length, capped at 64
bytes. Validate it as RFC3339 before exposing payload. Retain the first prefix for a logical
line and remove only continuation-frame prefixes, leaving timestamp-shaped job text intact.
Keep separate stdout/stderr requests, bounded streaming and replay behavior unchanged.

At all three lifecycle capture sites (poll, stop and final collection), handle a collection
failure through one result handler. Add a contextual diagnostic, save Ended/error before
normal labelled cleanup, and return the attempt. Do not recollect a corrupt stream during
settlement. Other observation/storage failures retain their existing propagation behavior.

## Verification

Fixture replay failed with the reported invalid-frame error before the decoder change. A
data-only lifecycle regression likewise failed when capture errors still propagated. Test
both stream orders, original timestamp values, empty responses, final output, continuation
prefixes and malformed/truncated frames. Run the existing Docker Desktop regressions and
the normal clippy, gate and final format checks. Use of the CI host is restricted to the labelled
capture probes; #44 verifies the resumed acceptance flow after merge.
