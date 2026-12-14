## Decision

Keep `/proc/sys/kernel/random/boot_id` on Linux. On macOS, use `sysctl -n kern.bootsessionuuid`
as the stable identity of a boot, rejecting command failures and empty output. Bound this command
with the existing GNU `timeout` dependency. Recovery compares the saved identity to the current
boot before settling an active attempt.

The UUID is independent of calendar-clock corrections. `kern.boottime` is unsuitable because
XNU adjusts that timestamp when the calendar clock moves forwards or backwards. Apple's
[clock source](https://github.com/apple-oss-distributions/xnu/blob/xnu-11417.140.69/osfmk/kern/clock.c)
shows those adjustments; the [sysctl source](https://github.com/apple-oss-distributions/xnu/blob/xnu-11417.140.69/bsd/kern/kern_sysctl.c#L2701)
exposes the boot-session UUID as a read-only string. The command boundary accepts a `Command`
so Linux tests can model both observations without changing the real host clock or global PATH.

Use `df -Pk <root>` on both platforms. Parse the last line's fourth whitespace-delimited column
as available 1024-byte blocks, then convert to bytes without wrapping. Reject failed commands
and malformed output rather than evicting from invalid observations. macOS's extra inode
columns and mount paths with spaces do not affect the available column.

Keep GNU `timeout` in existing Docker and Git calls. Document how Homebrew coreutils exposes
the unprefixed command on macOS. Linux-only paths inside job containers, reference fixtures,
and the pve operator notes remain intentional; Unix socket/symlink APIs work on both hosts.

## Verification

Add pure output regressions for Linux/macOS disk layouts and command failures, plus stable,
nonempty boot-identity checks on the executing platform. Model calendar-clock corrections in
both directions within one boot and a new boot session through the same sysctl command boundary
used on macOS. Run the targeted tests before the fix,
then the workspace clippy and gate. Record the platform actually checked; macOS needs its own
local Docker run and cannot be inferred from the Linux result.
