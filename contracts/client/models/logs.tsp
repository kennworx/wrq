import "@typespec/http";
using TypeSpec.Http;
namespace Wrq;

model LogWindow {
  from: uint64; count: uint64; total: uint64; lines: string[]; streams: string[];
  services: string[]; service_counts: Record<uint64>; sequences: uint64[];
  newlines: boolean[]; ended: boolean; reset: boolean;
  /** Time in milliseconds at which a stale historical snapshot was last verified. */
  stale_as_of?: uint64;
}
@error model NotFound { @statusCode statusCode: 404; @body body: ErrorBody; }
@error model LogExpired { @statusCode statusCode: 410; @body body: ErrorBody; }

/** A historical window is bounded like the current log. Attempt numbers start at one.
 * Historical search and raw download are not available; current log URLs remain unchanged. */
model AttemptLogExpiredBody { error: string; retention_age_s?: uint64; }
@error model AttemptLogExpired { @statusCode statusCode: 410; @body body: AttemptLogExpiredBody; }
@error model AttemptLogUnavailable { @statusCode statusCode: 503; @body body: ErrorBody; }

model LogSearch { q: string; matches: uint64[]; total_matches: uint64; scanned: uint64; ms: uint64; }
