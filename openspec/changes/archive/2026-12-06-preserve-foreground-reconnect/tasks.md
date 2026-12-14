## 1. Foreground reconnection

- [x] Reproduce the bare HTTP 404 and handle it within the existing reconnect window.
- [x] Carry the requested lease window over both submit transports and through restart.
- [x] Record when lease expiry caused cancellation; cover renewal and expiry with explicit clock ticks.
