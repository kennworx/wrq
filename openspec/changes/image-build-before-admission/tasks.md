## 1. Runner operation (#1124)

- [x] Parse the build quota, resolve Compose build inputs and derive the key.
- [x] Share builds and retain progress, output and the failure tail.

## 2. Runner readiness (#1129)

- [x] Report per-key readiness and shared failure output without changing the start path.
- [x] Keep build inputs available after the last requester leaves.

## 3. Admission (#1134, #1137)

- [x] Check local readiness before admission; expose waiting reasons and retain the failure tail for replay.
- [x] Check the selected runner in a pool before admission (#1137).

## 4. Build log and display

- [x] Retain sequenced build records at job level, including for pool jobs (#1125).
- [x] Expose the build-to-attempt replay feed (#1144).
- [x] Display the phase and live build output and document the job workflow (#1143).
