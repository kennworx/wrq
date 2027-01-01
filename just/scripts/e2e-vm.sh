#!/usr/bin/env bash
# Build natively. The guest sees only its own disks, not a writable checkout or
# the outer engine. Keep /work paths identical for Cargo's embedded binary paths.
set -euo pipefail
cd /work
export TMPDIR=/work/tmp
install -d /guest/work
if (( $# > 1 )); then echo 'e2e: expected at most one proof name' >&2; exit 64; fi
case "${1:-all}" in
    all|ci|quota|writes|privileged|oom|gate) printf '%s\n' "${1:-all}" >/guest/proof ;;
    *) echo 'usage: wrq run e2e [-- ci|quota|writes|privileged|oom|gate]' >&2; exit 64 ;;
esac
if [[ ${1:-all} == all || $1 == gate || $1 == ci ]]; then
    tar -C /base -cf /guest/gate.tar .
fi
tar --exclude=./target --exclude=./tmp -cf - . | tar -xf - -C /guest/work
targets=(-p wrq-runner -p wrq-cli --lib --test docker --test client --test e2e_cpu_quota)
if [[ ${1:-all} == ci ]]; then
    bash just/scripts/e2e-ci.sh native
    targets+=(-p wrq-manager --test docker_quint --test docker_tests_pool)
fi
cargo nextest archive "${targets[@]}" --archive-file /guest/tests.tar.zst
sccache --show-stats
install "$(command -v cargo-nextest)" /guest/usr/local/bin/cargo-nextest

# The sparse disk and the success channel disappear with the job's tmp volume.
disk=$TMPDIR/guest.ext4
verdict=$TMPDIR/verdict
# Gate fixtures enforce the default 50 GiB free-space floor after compilation.
cache_drive=()
if [[ -f /guest/gate.tar ]]; then
    # Never attach the same writable filesystem to two VMs. A concurrent
    # gate still runs, with Docker's ordinary disposable volumes.
    cache=/var/cache/e2e-gate/cache.ext4
    exec 9>"$cache.lock"
    if flock -n 9; then
        if [[ ! -f $cache ]]; then
            echo 'e2e: creating gate cache disk'
            truncate -s 96G "$cache.new"
            mkfs.ext4 -q -F -m 0 -L wrq-gate-cache "$cache.new"
            mv "$cache.new" "$cache"
        else
            echo 'e2e: reusing gate cache disk'
        fi
        cache_drive=(-drive "file=$cache,format=raw,if=virtio,discard=unmap")
        touch /guest/use-gate-cache
    else
        echo 'e2e: gate cache busy; using disposable volumes'
    fi
fi
truncate -s 160G "$disk"
mkfs.ext4 -q -F -L wrq-root -d /guest "$disk"
accel=(-accel kvm -cpu host)
if [[ ! -w /dev/kvm ]]; then
    echo 'KVM is unavailable; using software emulation. The full gate may exceed its deadline.' >&2
    accel=(-accel 'tcg,thread=multi' -cpu max)
fi
# Leave 1.5 GiB of the job's 8 GiB for QEMU and the outer job.
qemu-system-x86_64 "${accel[@]}" -smp 8 -m 6656 -display none -no-reboot -monitor none -serial stdio \
    -kernel /guest/boot/vmlinuz-* -initrd /guest/boot/initrd.img-* \
    -append 'root=LABEL=wrq-root rw console=ttyS0 net.ifnames=0 noresume panic=1 quiet systemd.mask=serial-getty@ttyS0.service' \
    -drive "file=$disk,format=raw,if=virtio" "${cache_drive[@]}" -nic user,model=virtio-net-pci \
    -device virtio-serial-pci -chardev "file,id=result,path=$verdict" \
    -device virtserialport,chardev=result,name=wrq.result
# QEMU can exit successfully after a guest crash or shutdown.
if [[ ! -f $verdict || $(<"$verdict") != passed ]]; then
    echo 'e2e: the guest did not confirm the requested tests passed' >&2
    exit 1
fi
