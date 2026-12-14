## Decision

Keep the last live and peak usage when stats returns EOF. For the Podman cgroup-path error,
inspect the sampled containers again and keep the prior usage only if one is no longer running.
Propagate other errors, including failed confirmation, with the original Docker diagnostic. The
next observation can settle the attempt or collect another sample.

## Verification

Exercise both responses and unrelated errors using the sampling regression, and run the
Docker-backed observation tests under load. Preserve outcome and exit-code assertions.
