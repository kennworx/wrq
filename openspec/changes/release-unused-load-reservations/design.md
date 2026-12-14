## Decisions

Keep the maximum of recent sampled CPU use and the clean profile's next 180 seconds. This retains imminent bursts but leaves later phases to live load observation and the existing load freeze. Use the existing conservative reservation when the inventory of running containers, a fresh sample for any of them, or usable profile data is unavailable. Take the peak of overlapping sample intervals, including recent readings from exited containers. Failed observations and recovery invalidate the live inventory. Newcomer, pending start, uncertain reclaim, and thaw checks keep their burst reservations.

After confirmation, a ramp can end once 60 seconds of common measured coverage and a full 60 seconds ahead in the clean profile both peak at no more than a quarter of declared CPUs. Allow less drift than a missed sampler pass between nominal sample intervals. It stays ended for the attempt; the independent settle time still applies.
