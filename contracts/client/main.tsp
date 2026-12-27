import "@typespec/http";
import "./models/hosts.tsp";
import "./models/cli.tsp";
import "./models/jobs.tsp";
import "./models/history.tsp";
import "./models/logs.tsp";

using TypeSpec.Http;

@service(#{ title: "wrq Client API" })
@doc("HTTP /api/v1 contract served by the wrq manager for the wrq CLI, wrq mcp, and the embedded React Web UI.")
@route("/api/v1")
namespace Wrq;

// Hosts, ledger, queue & config
@route("/status") @get op status(): Status;
@route("/hosts") @get op hosts(): Host[];
@route("/ledger") @get op ledger(): Host[];
@route("/queue") @get op queue(): Queue;
@route("/config") @get op config(): ConfigResponse;
@route("/queue/hold") @post op queueHold(@body body?: HoldRequestBody): QueueHoldResponse | BadRequest;
@route("/queue/release") @post op queueRelease(): QueueHoldResponse;

// CLI v1 client endpoints
@route("/client/version") @get op clientVersion(): ClientVersion;
@route("/client/versions") @get op clientVersions(): ClientVersion;
@route("/client/update") @get op clientUpdateStatus(): UpdateStatus;
@route("/client/update") @post op clientUpdate(@body body: UpdateRequest): UpdateReply;
@route("/client/update/progress") @get op clientUpdateProgress(@query version: string): UpdateProgress;
@route("/client/capabilities") @get op clientCapabilities(): ClientCapabilities;
@route("/client/status") @get op clientStatus(@query worktree?: string, @query id?: string): ClientStatus;

/** Submit a container or model-check job: gzip archive and job_file, with model metadata when
 * applicable. The lease travels only in X-Wrq-Lease. Retrying the same id follows the existing
 * model reuse and container idempotence rules. Each query value is at most 1024 UTF-8 bytes, with at most 32 args;
 * the encoded query is at most 4096 bytes. The job file is at most 65536 bytes. */
@route("/client/submit") @post op clientSubmit(
  /** Unique submission id. */ @query id: string,
  /** Source project. */ @query project: string,
  /** Source worktree path. */ @query worktree: string,
  /** Source agent, if any. */ @query agent?: string,
  /** Source branch or detached commit, if any. */ @query branch?: string,
  /** Git repository identity for base image alias ownership. */ @query repository?: string,
  /** Unauthenticated submitter label, if known. */ @query owner?: string,
  /** Job name in the job file. */ @query name: string,
  /** Command arguments, one query pair per argument. */ @query(#{name: "args", explode: true}) args?: string[],
  /** Model kind; absent for container jobs. */ @query kind?: "tla" | "quint",
  /** Selected configuration or Quint model path. */ @query configuration?: string,
  /** Explicit size override. */ @query size?: "small" | "medium" | "big",
  /** Advertised immutable checker identity. */ @query identity?: string,
  /** Foreground lease secret; never put it in a URL. */ @header("X-Wrq-Lease") lease?: string,
  /** Minimum foreground lease window, including call headroom, in milliseconds. */ @header("X-Wrq-Lease-Window-Ms") leaseWindowMs?: uint64,
  /** Saved opt-in for rerun after fenced placement loss. */ @header("X-Wrq-Rerun-On-Loss") rerunOnLoss?: boolean,
  /** Run ASAP bypassing numeric priority, non-critical reservations, and skip-ahead; checked on arrival. */ @header("X-Wrq-Critical") critical?: boolean,
  /** Bypass cached ended results and start a fresh attempt. */ @header("X-Wrq-No-Cache") noCache?: boolean,
  /** Expected canonical source tree SHA-256 (`sha256:<64-hex>`); coordinator rejects container upload on mismatch. */ @header("X-Wrq-Expect-Source-Sha256") expectSourceSha256?: string,
  @multipartBody body: { archive: HttpPart<File<"application/gzip">>; job_file: HttpPart<string>; }
): ClientStatus;

/** Replace a ResumeFailed check using its saved inputs. */
@route("/client/submit-from") @post op clientSubmitFrom(
  @query id: string, @query worktree: string, @query size: "small" | "medium" | "big"
): ClientStatus;

// --paused and --at-cap are applied by the client after this response, not by the exec verb.
@route("/client/ls") @get op clientLs(@query worktree?: string, @query id?: string, @query limit?: uint64, @query before?: string): ClientLs;

@route("/client/cancel") @post op clientCancel(@body body: ClientCancelRequest): ClientStatus;
@route("/client/cancel-all") @post op clientCancelAll(@body body: ClientCancelAllRequest): ClientStatus;
@route("/client/priority") @post op clientPriority(@body body: ClientPriorityRequest): ClientStatus;
@route("/client/pause") @post op clientPause(@body body: ClientPauseRequest): ClientStatus;
@route("/client/freeze") @post op clientFreeze(@body body: ClientFreezeRequest): ClientStatus;
@route("/client/unfreeze") @post op clientUnfreeze(@body body: ClientUnfreezeRequest): ClientStatus;
@route("/client/hold") @post op clientHold(@body body: ClientHoldRequest): ClientStatus;
@route("/client/release") @post op clientRelease(@body body: ClientReleaseRequest): ClientStatus;
@route("/client/resume") @post op clientResume(@body body: ClientResumeRequest): ClientStatus;
@route("/client/queue-hold") @post op clientQueueHold(@body body: ClientQueueHoldRequest): ClientQueueStatus;
@route("/client/queue-release") @post op clientQueueRelease(@body body: ClientQueueReleaseRequest): ClientQueueStatus;
@route("/client/reload") @post op clientReload(@body body: ClientReloadRequest): ClientReload;
@route("/client/queue-status") @get op clientQueueStatus(): ClientQueueStatus;

@route("/client/runs") @get op clientRuns(
  @query project: string, @query job: string, @query configuration: string,
  @query outcome?: string, @query complete?: boolean, @query engine?: string,
  @query spec_hash?: string, @query config_hash?: string, @query comparable?: boolean
): ClientRuns;

@route("/client/series") @get op clientSeries(@query id: string): ClientSeries;

/** Renew the foreground lease using the exec wait rules. The secret travels only in the header. */
@route("/client/lease") @post op clientLease(
  @query id: string, @query worktree?: string, @header("X-Wrq-Lease") lease: string
): ClientLeaseRenewal;

/** Return on completion or state change, or after WAIT_POLL_BOUND (0.25 seconds); repeat while not ended. */
@route("/client/wait") @get op clientWait(@query id: string): ClientWaitResult;

/** Return at most 128 KiB on UTF-8 character boundaries, or an empty chunk after a one-second server-side wait.
 * Resend next.seq and next.offset; gap means retention omitted records. ended and exit_code apply at the end of output. */
@route("/client/replay") @get op clientReplay(
  @query id: string, @query seq: uint64, @query offset: uint64, @query attempt?: uint64
): ClientReplay;

// Jobs & controls
@route("/jobs") @get op jobs(
  @query project?: string, @query worktree?: string, @query kind?: string, @query outcome?: string,
  @query limit?: uint64, @query before?: string, @query all?: string
): JobsResponse;
@route("/jobs/{id}") @get op jobDetail(@path id: string): JobDetail | NotFound;
@route("/jobs/{id}/build-log") @get op jobBuildLog(
  @path id: string, @query from?: uint64
): BuildLog | NotFound;
@route("/jobs/{id}/comparison") @get op jobComparison(@path id: string): ComparisonAnswer | NotFound;
@route("/jobs/{id}/priority") @patch op jobPriority(@path id: string, @body body: PriorityRequestBody): JobControlResponse | BadRequest | NotFound;
@route("/jobs/{id}/cancel") @post op jobCancel(@path id: string): JobControlResponse | NotFound;
@route("/jobs/{id}/pause") @post op jobPause(@path id: string): JobControlResponse | NotFound;
@route("/jobs/{id}/resume") @post op jobResume(@path id: string, @body body?: ResumeRequestBody): JobControlResponse | BadRequest | NotFound;
@route("/jobs/{id}/freeze") @post op jobFreeze(@path id: string): JobControlResponse | NotFound;
@route("/jobs/{id}/unfreeze") @post op jobUnfreeze(@path id: string): JobControlResponse | NotFound;
@route("/jobs/{id}/hold") @post op jobHold(@path id: string, @body body?: HoldRequestBody): JobControlResponse | BadRequest | NotFound;
@route("/jobs/{id}/release") @post op jobRelease(@path id: string): JobControlResponse | NotFound;

// History & stats
@route("/stats") @get op stats(
  @query project?: string, @query kind?: string, @query outcome?: string, @query window?: string
): Stats;
@route("/history/runs") @get op historyRuns(
  @query project: string, @query job: string, @query configuration: string,
  @query outcome?: string, @query complete?: boolean, @query engine?: string,
  @query spec?: string, @query config?: string, @query comparable?: boolean
): RunList | BadRequest;
@route("/history") @get op history(
  @query project?: string, @query worktree?: string, @query kind?: string, @query outcome?: string,
  @query from?: uint64, @query to?: uint64, @query limit?: uint64, @query offset?: uint64
): History | BadRequest;
@route("/history/runs/{id}/series") @get op historyRunSeries(@path id: string): ClientRunSeries | NotFound;

// Logs
@route("/jobs/{id}/log") @get op logWindow(
  @path id: string, @query from?: uint64, @query count?: uint64,
  @query stream?: string, @query service?: string
): LogWindow | BadRequest | NotFound | LogExpired;
@route("/jobs/{id}/attempts/{n}/log") @get op attemptLogWindow(
  @path id: string, @path n: uint32, @query from?: uint64, @query count?: uint64,
  @query stream?: string, @query service?: string
): LogWindow | BadRequest | NotFound | AttemptLogExpired | AttemptLogUnavailable;
@route("/jobs/{id}/log/search") @get op logSearch(
  @path id: string, @query q?: string, @query limit?: uint64
): LogSearch | BadRequest | NotFound | LogExpired;
