## Why

`just ci` goes through wrq only when a `wrq` client is found, and no Worker's checkout has one, so every Worker's CI still ran through the interim script and its CI slots (#221). The owner decided that wrq runs its own CI and that the external project runs its jobs through wrq.

## What Changes

- `just ci gate|test|clippy` builds the client from the checkout when none is found (`WRQ_BIN`, `tmp/wrq`, `wrq` on `PATH`): `cargo build --release -p wrq-cli`, copied to `tmp/wrq`, once. No Rust toolchain, a failed build or `WRQ_CI_VIA=script` run the script as before; `WRQ_CI_VIA=wrq` fails on a failed build.
- The CI image carries no `wrq` (the smaller choice: no image revision to bump and pin).
- The script's CI slots (`WRQ_CI_SLOTS`) stay in the script only; a run through wrq is admitted by wrq's ledger and the host config.

The client lookup (`WRQ_BIN`, `tmp/wrq`, `wrq` on `PATH`) is specified by `dogfood-just-ci`; this change adds the build as the last step of it, so read the two together once both are archived.

## Capabilities

### Modified Capabilities

- `ci-runs`: the wrq client is built when missing; the wrq path takes no CI slots.

## Impact

`just/scripts/ci-via.sh`, `just/tests/ci-via-test.sh` and `just/README.md`. No Rust or wire change.
