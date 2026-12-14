## Decision

Use avg10 for busy CPUs and both avg10 and avg60 for the overbooking threshold. Only active ramps and starts not yet represented in avg10 can increase the CPU count above measured busy. Keep incomplete reclaim reservations because the last sample cannot establish the containers' placement. Keep thaw accounting separate and unchanged.
