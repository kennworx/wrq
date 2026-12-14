Archive validation resolves relative link targets through the complete normalized link map,
including forward references. It refuses escape and cyclic/unresolvable chains. Regular files
are extracted before links are created, so a tar entry cannot write through a symlink parent.
The same link validation runs before a content-cache hit is accepted.

Before the runner deletes an attempt under age/disk-floor retention, it syncs a durable expiration
record outside the attempt directory. This record retains final attempt facts without logs, so
restart also recovers an outcome not yet observed by the coordinator. The log page returns an
expiration notice when that record exists. The coordinator returns its outcome unchanged.
Missing files without an expiration record still report a host fault. Expired ids cannot be reused.

Log pages compare the reconnect cursor with retained sequence positions, inserting notices only
for newly skipped intervals. The returned cursor acknowledges both records and gaps, including a
dropped tail. Output removed while collecting a large batch also consumes cursor positions. Fresh
waits keep the existing whole-log omission marker. The JSON request/response shapes stay unchanged.
