#!/usr/bin/env bash
# Keep the Actions workspace, runner credentials and command files outside the guest.
set -euo pipefail
if [[ ! -c /dev/kvm || ! -w /dev/kvm ]]; then
    echo 'E2E needs a KVM-enabled GitHub runner with access to /dev/kvm' >&2
    exit 1
fi
mkdir -p /work/tmp
git archive "${GITHUB_SHA:?}" | tar -xf - -C /work
exec bash /work/just/scripts/e2e-entry.sh bash just/scripts/e2e-vm.sh ci
