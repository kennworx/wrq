## 1. Attempt-aware replay

- [x] Announce a multi-attempt job once on the notice channel and send its attempt with subsequent replay requests.
- [x] Reset the cursor and announce a changed attempt; preserve single-attempt and older-coordinator behaviour.
- [x] Cover each case with focused follower tests.
