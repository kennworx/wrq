## Decisions

The runner contract compiles separately from the existing client/page API. The two generated clients share a runner `Api` trait. The generated HTTP client can also use the coordinator's existing exec code as a transport: the HTTP frame is local, the verb must agree with the route, and only the raw exec JSON is passed back. Runner refusals remain JSON replies, not transport failures. The synchronous coordinator keeps its current error and version checks.

Embedded job, attempt and other domain records not independently modeled in TypeSpec keep the Rust serde shape. No listener is added. Start variants and image checks may carry a base64 gzip job tree; the complete irpc message is limited to 16 MiB. Before using irpc for these operations, #1354 must transfer large archives separately via chunks or blobs and reference them by content identity.
