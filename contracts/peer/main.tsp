import "@typespec/http";

using TypeSpec.Http;

@service
@route("/peer/v1")
namespace Peer;

// DRAFT: wrq/peer/1 ALPN. See docs/peer-contract.md.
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

model Capacity {
  kind: Kind;
  platform: string;
  cpus: uint32;
  memory_mib: uint64;
}
model CapacityReply { free: Capacity[]; }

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
  @doc("Origin-issued expiry as UTC Unix milliseconds, not time since delivery.")
  expires_at_ms: uint64;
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

@post @route("/capacity") op capacity(@body body: Query): CapacityReply;
@post @route("/offer") op offer(@body body: Offer): Accepted | Refusal;
@post @route("/renew") op renew(@body body: Renew): Grant | Refusal;
@post @route("/status") op status(@body body: Attempt): Status | Refusal;
@post @route("/cancel") op cancel(@body body: Attempt): Status | Refusal;
@post @route("/policy") op policy(@body body: Query): PolicySummary;
