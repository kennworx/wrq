#!/usr/bin/env bash
# Runs only in the throwaway guest. Never point either the CLI or wrq at an
# inherited engine. The default Docker context is deliberately unused.
set -euo pipefail
cd /work
trap 'echo "e2e: guest failed at line $LINENO: $BASH_COMMAND" >&2' ERR
hypervisor=$(systemd-detect-virt --vm)
[[ $hypervisor == kvm || $hypervisor == qemu ]]
[[ $(stat -fc %T /sys/fs/cgroup) == cgroup2fs ]]
if [[ $EUID == 0 ]]; then
    echo "e2e: guest hypervisor: $hypervisor"
    udevadm wait --timeout=30 /dev/virtio-ports/wrq.result /sys/class/net/eth0
fi
export WRQ_CONTEXT=default WRQ_E2E_ARCHIVE=/tests.tar.zst
export DOCKER_BUILDKIT=0 COMPOSE_BAKE=false
mkdir -p tmp
selected=$(</proof)
echo "e2e: selected $selected"
extended=false
if [[ $selected == ci ]]; then
    selected=all
    extended=true
fi

completed=0
proof() {
    echo "e2e: $1"
    local name
    name=$(awk -v group="$1" '$1 == group {print $2}' just/deps/e2e-tests)
    bash just/scripts/e2e.sh --run-ignored all --no-tests fail -E "test(=$name)" --no-capture || return 1
    ((completed += 1))
}

if [[ $(id -un) == proof ]]; then
    export WRQ_TEST_DOCKER_CONTEXT=quota
    export WRQ_E2E_CPU_QUOTA=1 WRQ_E2E_QUOTA_CPUS=0,1,2
    systemctl --user start podman.socket
    timeout 10 docker context create quota --docker "host=unix://$XDG_RUNTIME_DIR/podman/podman.sock"
    proof quota
    exit
fi

ip link set eth0 up
ip addr add 10.0.2.15/24 dev eth0
ip route add default via 10.0.2.2
cp /etc/guest-resolv.conf /etc/resolv.conf
# Keep the gate build context independent of the test binaries and state.
cp -a /work /gate
export WRQ_BIND_GATE_TREE=/gate
failed=0
if [[ $selected == all || $selected == quota ]]; then
    systemctl start user@1100.service
    chown proof:proof /work /work/tmp
    if runuser -u proof -- env XDG_RUNTIME_DIR=/run/user/1100 bash just/scripts/e2e-guest.sh; then
        ((completed += 1))
    else
        journalctl --no-pager -u user@1100.service -p err -n 10
        failed=1
    fi
    if [[ $selected == quota ]]; then
        if (( failed )); then exit 1; fi
        echo passed >/dev/virtio-ports/wrq.result
        exit
    fi
fi

export WRQ_TEST_DOCKER_CONTEXT=engine
endpoint=unix:///run/e2e-docker.sock
timeout 10 docker context create engine --docker "host=$endpoint"
systemd-run --unit=e2e-docker --property=Delegate=yes --property=Type=notify \
    dockerd --host="$endpoint" --containerd=/run/containerd/containerd.sock
engine=(timeout 600 docker --context engine)
if [[ -f /use-gate-cache ]]; then
    # Reserve these names before any engine test creates a disposable volume
    # with the same name. The nested gate's project is "wrq".
    mount -o noatime,discard LABEL=wrq-gate-cache /mnt
    for volume in wrq-tools wrq-vol-wrq-{cargo-registry,sccache,pnpm-store}; do
        mkdir -p "/mnt/$volume"
        component=job
        if [[ $volume == wrq-tools ]]; then component=tools; fi
        "${engine[@]}" volume create --driver local --opt type=none \
            --label wrq.persistent=true --label wrq.managed=true \
            --label "wrq.created=$(date +%s%3N)" --label "wrq.component=$component" \
            --opt "device=/mnt/$volume" --opt o=bind "$volume"
        [[ $("${engine[@]}" volume inspect -f '{{.Options.device}}' "$volume") == "/mnt/$volume" ]]
        [[ $("${engine[@]}" volume inspect -f '{{index .Labels "wrq.persistent"}}' "$volume") == true ]]
    done
    df -h /mnt
fi
pull() {
    local output
    echo "e2e: pulling $1"
    if ! output=$("${engine[@]}" pull -q "$1" 2>&1); then
        echo "$output" >&2
        # Resume a truncated layer transfer once. Never retry a test or a registry refusal.
        [[ $output == *'unexpected EOF'* ]] || return 1
        "${engine[@]}" pull -q "$1"
    fi
}
if [[ $selected == all || $selected == writes ]]; then
    pull mirror.gcr.io/library/busybox:1.36
    "${engine[@]}" tag mirror.gcr.io/library/busybox:1.36 busybox:1.36
    proof writes || failed=1
fi
if [[ $selected == all || $selected == privileged ]]; then
    proof privileged || failed=1
fi
if [[ $selected == all || $selected == oom ]]; then
    pull mirror.gcr.io/library/alpine:3.20
    "${engine[@]}" tag mirror.gcr.io/library/alpine:3.20 alpine:3.20
    proof oom || failed=1
fi
if [[ $selected == all || $selected == gate ]]; then
    # Keep swap off during the kernel OOM proof. The nested compiler can
    # use the guest disk for peaks without exhausting the outer job.
    install -m 600 /dev/null /gate.swap
    fallocate -l 8G /gate.swap
    mkswap /gate.swap
    swapon /gate.swap
    # The guest and gate base inherit the same generic image environment.
    # Keep failing test output next to the verdict even if the build log loses its middle.
    changes=(--change 'ENV NEXTEST_FAILURE_OUTPUT=immediate-final')
    while IFS= read -r setting; do
        changes+=(--change "ENV $setting")
    done </etc/gate-base.env
    "${engine[@]}" import "${changes[@]}" /gate.tar wrq-job:current
    if $extended; then
        # The model and forge fixtures time their checks, not cold image pulls.
        for image in "ghcr.io/martynovs/wrq-model-check:$(<docker.compose/model-check-image-tag)" \
            mirror.gcr.io/library/postgres:17-alpine mirror.gcr.io/library/docker:cli \
            code.forgejo.org/forgejo/runner:13.2.0; do
            pull "$image"
        done
        bash just/scripts/e2e-ci.sh docker || failed=1
    fi
    proof gate || failed=1
    if [[ -f /use-gate-cache ]]; then
        du -sh /mnt/wrq-*
    fi
fi
expected=1
if [[ $selected == all ]]; then expected=5; fi
if (( failed || completed != expected )); then
    echo "e2e: passed $completed of $expected requested proofs" >&2
    journalctl --no-pager -u e2e-docker -p err -n 10
    exit 1
fi
echo passed >/dev/virtio-ports/wrq.result
