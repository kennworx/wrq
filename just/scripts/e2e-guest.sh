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

completed=0
proof() {
    echo "e2e: $1"
    bash just/scripts/e2e.sh --run-ignored all --no-tests fail -E "test(=$1)" --no-capture || return 1
    ((completed += 1))
}

if [[ $(id -un) == proof ]]; then
    export WRQ_TEST_DOCKER_CONTEXT=quota
    export WRQ_E2E_CPU_QUOTA=1 WRQ_E2E_QUOTA_CPUS=0,1,2
    systemctl --user start podman.socket
    timeout 10 docker context create quota --docker "host=unix://$XDG_RUNTIME_DIR/podman/podman.sock"
    proof e2e_four_busy_services_share_one_quota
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
if [[ $selected == all || $selected == writes ]]; then
    "${engine[@]}" pull -q mirror.gcr.io/library/busybox:1.36
    "${engine[@]}" tag mirror.gcr.io/library/busybox:1.36 busybox:1.36
    proof core::runner_tests::e2e::real_container_write_is_recorded || failed=1
fi
if [[ $selected == all || $selected == privileged ]]; then
    proof e2e_compose_db::docker_compose_db_privileged_refusals_and_accepted_job || failed=1
fi
if [[ $selected == all || $selected == oom ]]; then
    "${engine[@]}" pull -q mirror.gcr.io/library/alpine:3.20
    "${engine[@]}" tag mirror.gcr.io/library/alpine:3.20 alpine:3.20
    proof e2e::docker_kernel_oom_evidence_under_concurrent_load || failed=1
fi
if [[ $selected == all || $selected == gate ]]; then
    # Keep swap off during the kernel OOM proof. The nested compiler can
    # use the guest disk for peaks without exhausting the outer job.
    install -m 600 /dev/null /gate.swap
    fallocate -l 8G /gate.swap
    mkswap /gate.swap
    swapon /gate.swap
    # The guest and gate base inherit the same generic image environment.
    changes=()
    while IFS= read -r setting; do
        changes+=(--change "ENV $setting")
    done </etc/gate-base.env
    "${engine[@]}" import "${changes[@]}" /gate.tar wrq-job:current
    proof e2e::docker_wrq_gate_runs_unmodified_compose_as_a_job || failed=1
fi
expected=1
if [[ $selected == all ]]; then expected=5; fi
if (( failed || completed != expected )); then
    echo "e2e: passed $completed of $expected requested proofs" >&2
    journalctl --no-pager -u e2e-docker -p err -n 10
    exit 1
fi
echo passed >/dev/virtio-ports/wrq.result
