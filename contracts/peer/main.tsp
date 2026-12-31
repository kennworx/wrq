import "@typespec/http";

using TypeSpec.Http;

@service(#{ title: "wrq Peer API" })
@doc("Authenticated manager-to-manager peer-site work-stealing contract over iroh (ALPN wrq/peer/1).")
@route("/peer/v1")
namespace Peer;

// DRAFT: wrq/peer/1 ALPN. See mdbook/reference/peer-contract.md.
enum Kind { Container: "container", Tla: "tla", Quint: "quint" }
enum Size { Small: "small", Medium: "medium", Big: "big" }
enum State {
  Accepted: "accepted",
  Leased: "leased",
  Running: "running",
  Cancelling: "cancelling",
  Finished: "finished",
  Lost: "lost",
}
enum Outcome {
  Passed: "passed",
  Failed: "failed",
  Oom: "oom",
  Timeout: "timeout",
  Cancelled: "cancelled",
  Error: "error",
  Paused: "paused",
  Unexpected: "unexpected",
}
enum Reason {
  Policy: "policy",
  Capacity: "capacity",
  Unsupported: "unsupported",
  Conflict: "conflict",
  UnknownAttempt: "unknown_attempt",
  StaleLease: "stale_lease",
  Terminal: "terminal",
}

model Query {}

enum QueueSyncKind {
  Snapshot: "snapshot",
  Delta: "delta",
  Heartbeat: "heartbeat",
}

// r[verify cluster.peer-privacy]
model QueueSyncEntry {
  @doc("Opaque per-peer entry identity; never a local path or internal host label.")
  entry_id: string;
  @doc("Canonical forge URL + full project path (e.g. `https://github.com/martynovs/wrq`), or bare project name when no remote exists.")
  project: string;
  @doc("Display job name from the job declaration.")
  job_name: string;
  @doc("Optional git branch display name.")
  branch?: string;
  kind: Kind;
  platform: string;
  cpus: uint32;
  memory_mib: uint64;
  timeout_secs: uint64;
  @doc("Coarse wait age in seconds.")
  wait_secs: uint64;
}

model QueueSyncPush {
  @doc("Monotonic per-peer sequence number.")
  seq: uint64;
  kind: QueueSyncKind;
  @doc("Full filtered snapshot (for snapshot) or added/updated entries (for delta); empty for heartbeat.")
  entries: QueueSyncEntry[];
  @doc("Opaque entry IDs removed since the previous sequence (for delta); empty otherwise.")
  removed_entry_ids: string[];
}

model QueueSyncAck {
  @doc("Highest contiguous sequence number applied by the receiver.")
  applied_seq: uint64;
  @doc("True when the receiver detected a sequence gap or staleness and needs a fresh snapshot.")
  needs_snapshot: boolean;
}

enum ClaimRefusalReason {
  Taken: "taken",
  Started: "started",
  Expired: "expired",
  Policy: "policy",
}

model ClaimRequest {
  @doc("Opaque entry identity from a fresh peer queue snapshot or delta.")
  entry_id: string;
  @doc("Stealing site's local steal placeholder identity.")
  placeholder_id: string;
}

model ClaimReply {
  granted: boolean;
  @doc("Opaque claim identity bound to the subsequent Offer when granted.")
  claim_id?: string;
  @doc("Bounded refusal reason when not granted.")
  refusal?: ClaimRefusalReason;
}

enum CompleteStatus {
  Accepted: "accepted",
  Rejected: "rejected",
}

model CompleteRequest {
  attempt: Attempt;
  @doc("The held grant under which execution finished before expiry.")
  grant: Grant;
  outcome: Outcome;
  @doc("Optional container exit code when available.")
  exit_code?: int32;
  @doc("Optional content hash (`sha256:<hex>`) of the bounded final job log blob.")
  log_blob_hash?: string;
  @doc("Optional byte length of the bounded final job log blob.")
  log_blob_bytes?: uint64;
}

model CompleteReply {
  status: CompleteStatus;
}

model ForgeFacts {
  forge: string;
  repository: string;
  actor: string;
  branch: string;
  event: string;
  ref: string;
}
model SourceFacts {
  @doc("Peer-scoped opaque selectors for policy; never a job name or worktree path.")
  project_selector: string;
  job_selector: string;
  privileged: boolean;
  forge?: ForgeFacts;
}
model Offer {
  attempt: Attempt;
  grant: Grant;
  @doc("Claim identity granted by the owner for this steal placeholder; required for v1 work stealing.")
  claim_id?: string;
  kind: Kind;
  size?: Size;
  platform: string;
  cpus: uint32;
  memory_mib: uint64;
  source: SourceFacts;
  @doc("Content identity in algorithm:digest form; the archive bytes travel separately.")
  archive_hash: string;
}
model Accepted {
  @doc("Opaque identity scoped to the executing mgr.")
  host_id: string;
  grant: Grant;
}
model RefusalDetail {
  reason: Reason;
  @doc("Required for a definitive Offer refusal: the grant recorded with the decision, not a later grant in a replay. Absent otherwise.")
  decision_grant?: Grant;
}
model Refusal {
  @statusCode status: 409;
  @body body: RefusalDetail;
}

model Attempt {
  @doc("Opaque attempt identity scoped to the authenticated origin mgr, not a job name.")
  attempt_id: string;
  lease_id: string;
}
model Grant {
  sequence: uint64;
  @doc("Origin-issued expiry as UTC text at millisecond precision, not time since delivery.")
  @format("date-time") expires_at: string;
}
model Renew {
  attempt: Attempt;
  grant: Grant;
}
model Status {
  state: State;
  @doc("The grant held at the reported transition, not a later grant in flight.")
  grant: Grant;
  @doc("Required for finished; absent otherwise. Lost is a state, not an execution outcome.")
  outcome?: Outcome;
}
model PolicySummary {
  kinds: Kind[];
  platforms: string[];
  max_cpus: uint32;
  max_memory_mib: uint64;
  forge_jobs: boolean;
  privileged: boolean;
}

@post @route("/offer") op offer(@body body: Offer): Accepted | Refusal;
@post @route("/renew") op renew(@body body: Renew): Grant | Refusal;
@post @route("/status") op status(@body body: Attempt): Status | Refusal;
@post @route("/cancel") op cancel(@body body: Attempt): Status | Refusal;
@post @route("/policy") op policy(@body body: Query): PolicySummary;
@post @route("/queue_sync") op queueSync(@body body: QueueSyncPush): QueueSyncAck;
@post @route("/claim") op claim(@body body: ClaimRequest): ClaimReply;
@post @route("/complete") op complete(@body body: CompleteRequest): CompleteReply;
