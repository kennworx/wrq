## Decision

Use the Docker logs API's eight-byte message headers, reached through `docker system dial-stdio`
so Docker still selects its daemon connection. HTTP/1.0 gives a close-delimited response without
an additional HTTP chunk encoding. Keep the input pipe open while reading, since half-closing
early can cancel Docker's request context and truncate the response.

Read stdout and stderr separately. A bounded Read adapter removes the fixed timestamp prefix of
each frame, retaining only the first prefix for each logical line. It streams payload bytes into
the existing bounded line reader without allocating a frame-sized buffer. Timestamp-shaped job
text is preserved, including text at a frame boundary. Malformed/truncated framing returns an
observation error rather than silently storing partial output.

The service integration follow-ups from the review remain outside this fix: synchronous builds
block serialized calls; polling replays whole logs and syncs state; one corrupt attempt can block
maintenance; Mac test portability; ties at millisecond precision; and wiring host-config values.
The README now states the synchronous-build/timeout-clock limitation explicitly.

## Verification

Observe the Docker long-line regression fail before the fix, then pass with exact stdout/stderr
payload equality and subsequent-line checks. Pure tests cover frame-sized and short reads,
timestamp-shaped job text, malformed/truncated frames, bounded HTTP headers and response errors.
Run clippy, the project gate and format, and verify the committed head before pushing.
