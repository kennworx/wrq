## 1. Remove prepared builds after teardown

- [x] Capture the settled claim's image IDs at cleanup and honor the teardown grace.
- [x] Run guarded removal off the service loop without a full image inventory.
- [x] Cover sharing, failed deletion and the accepted tokenless pre-create race.
