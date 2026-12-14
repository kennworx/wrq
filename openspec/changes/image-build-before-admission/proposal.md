## Why

Compose image builds currently reserve the job's CPUs and memory, while the job shows Running even though its service has not started (#1121).

## What Changes

- Add a runner operation that shares image builds by input key, limits their CPUs and memory, and keeps their logs.
- In #1129, report per-key readiness and keep the runner's build inputs alive independently of requesters.
- In #1134, check images on the selected host before admission and expose waiting reasons and build logs.
- In #1125, retain sequenced build records at job level. In #1144, expose the combined replay feed; in #1143, display it in `wrq wait` and on the job page.

## Capabilities

### Modified Capabilities

- `container-runner`: create an image build operation before wiring it into admission.

## Impact

Host config, the runner's image and log storage, and later the coordinator and client display. The runner operation and readiness steps leave the existing Compose start path unchanged.
