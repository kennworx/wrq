## Decisions

Reuse the five-second Linux thread CPU meter. The minute recorder subtracts successive cumulative readings taken at observed minute crossings. It arms on the first crossing after attachment, and skips intervals that miss a minute or whose wall and monotonic elapsed times disagree by more than 100 ms. Already observed CPU stays on its thread name even after an exit. The `exited` row receives all remaining CPU, including CPU of threads not observed, exit tails and procfs read skew. If the observed sum is higher than the process delta, scale the groups down proportionally with exact integer reconciliation.

Take queue counts from the published queue snapshot, with no state lock. Connection count is open TCP connections held by the process, excluding listeners; it includes client and outbound sockets. Unavailable gauges remain NULL. Gauges are point observations at the end of the minute interval.

Write all three tables atomically through `SampleStore`. Use a separate watermark to reject expired writes and keep at least 24 hours of runner minutes, even if job sample retention is shorter. Primary keys reject duplicate minutes. The same retention transaction rolls old minutes into hourly records keyed by build (and thread name for thread records). Rollups sum CPU and keep the maximum of observed gauges, preserving NULL when all readings are unknown.

At each boundary read the existing route counter, including its latency histogram, without a lock
or any new per-request work. Subtract bucket counts before taking percentiles. Record only classes
with new requests or new bytes, so a stream can contribute bytes to a later minute without a second
request or any latency figures. Fields are observational, just like the lifetime report.
Hourly path rollups sum counts and keep maxima of minute percentiles, not hourly percentiles.

Stats shows CPU for the last hour and day independently of job filters, combining retained minutes
with older hourly rollups whose start is in the window. It shows the number of sampled minutes;
pre-upgrade rollups that cross the start of the window are excluded. The version
reply supplies the latest stored minute separately from the live readings, with its age in the CLI.
Both response fields are optional.
