## 1. Separate cleanup from quota retirement

- [x] Reproduce grant retention and repeated Docker inventory with fake Docker and a fake helper.
- [x] Persist Docker cleanup, release the grant on that observation and retry the saved slice independently.

## 2. Retire abandoned conmon processes

- [x] Verify the process and container before signaling; cover lookup failures and live containers.
- [x] Report the pending processes and document the host helper rollout.
