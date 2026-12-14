## Design

Read the metric store when serving a single-job detail, on both the active snapshot and ended-job paths. Aggregate the known attempt windows, including the running attempt through the current time, and name attempts whose window or raw readings are unknown. Retrieve settled figures by attempt and the last ten eligible figures by container grouping key. CI grouping awaits #962.

The metric store is optional: a failed open or query leaves the job detail available and reports figures as unavailable, not as missing samples. Query errors are logged once. The endpoint does not attribute missing readings to expiration.
