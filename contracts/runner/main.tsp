import "@typespec/http";

using TypeSpec.Http;

@service(#{ title: "wrq Runner API" })
@doc("Manager-to-runner contract over LAN QUIC (noq), iroh QUIC (ALPN wrq/runner/1), and local Unix socket (runner.sock).")
@route("/api/v1/runner")
namespace Runner;

// Common wire envelope fields shared by all runner operations.
model RequestHeader {
  version: uint32;
  verb: string;
  id: string;
  expected_host?: string | null;
}

model ReplyHeader {
  host: string | null;
  instance?: string;
  version: uint32;
  error: string | null;
}

model Sequence {
  instance: string;
  number: uint64;
}

model PlacementGrant {
  instance: string;
  @format("date-time") deadline: string;
}

model PlacementMove {
  instance: string;
  generation: uint64;
  cpus: uint32[];
  @doc("Move within the lent pool. The exec writer includes this flag; older requests may omit it, meaning false.")
  lent?: boolean;
}

model DiskSpace {
  filesystem: string;
  free_bytes: uint64;
  total_bytes: uint64;
}

@doc("Logical file bytes by kind in one host's state volume. Partial scans cover only the files visited.")
model StateVolumeSize {
  database_bytes: uint64;
  backups_bytes: uint64;
  attempts_bytes: uint64;
  archives_bytes: uint64;
  samples_bytes: uint64;
  partial: boolean;
  @doc("Kinds that did not finish: partial means a subtotal is present; unknown means there is no subtotal and the byte field is only a placeholder.")
  incomplete?: Record<string>;
}

enum LogStream { Stdout, Stderr, Marker }
enum LogState { Kept, Expired, Missing }
enum ClosedStart {
  NotStarted: "not_started",
  Running: "running",
  FinishedAndCleanedUp: "finished_and_cleaned_up",
}

model LogLine {
  sequence: uint64;
  newline: boolean;
  @format("date-time") timestamp: string;
  service: string;
  stream: LogStream;
  text: string;
}

// --- Host info & telemetry ---

model RunnerInfoRequest {
  ...RequestHeader;
  after?: uint64;
}

model RunnerInfoReply {
  ...ReplyHeader;
  volumes: string[];
  volumes_error?: string;
  runner_version?: string;
  model_dispatch_fence?: boolean;
  start_confirmation_fence?: boolean;
  placement_lease?: boolean;
  placement_settlement?: boolean;
  placement_prepare_launch?: boolean;
  disk?: DiskSpace[];
  state_volume?: StateVolumeSize;
  image_report?: unknown;
  disk_writes?: unknown;
  cpu_pressure?: unknown;
  cpu_loads?: unknown;
  cpu_load_age?: unknown;
  topology?: unknown | null;
  retention_policy?: unknown | null;
}

// --- Job lifecycle & control ---

@doc("Runner-local history probe. The timestamp and count are both absent for a missing row. Changing runner instance invalidates either observation.")
model AttemptVersion {
  instance: string;
  @format("date-time") updated_at?: string;
  log_count?: uint64;
}

model JobControlRequest {
  ...RequestHeader;
  after?: uint64;
  freeze_revision?: uint64;
  placement_move?: PlacementMove;
  retired_attempts?: string[];
  live_attempts?: string[];
  cached_attempts?: Record<AttemptVersion>;
  @doc("Read only settled history, without requesting launch or cleanup proof.")
  settled_history?: boolean;
  @doc("During a history refresh, report a missing attempt separately from a recovery failure.")
  retention_refresh?: boolean;
  checkpoint_refs?: string[];
  model_dispatch_instance?: string;
  start_confirmation_instance?: string;
  check_lent_create?: boolean;
}

model JobControlReply {
  ...ReplyHeader;
  attempt_version?: AttemptVersion;
  @doc("The requested settled attempt has neither a row nor an expiry marker. Not evidence of cleanup or non-start.")
  missing_attempt?: string;
  changed_attempts?: string[];
  attempt: unknown;
  safe_to_release: boolean;
  not_accepted?: boolean;
  model_never_started?: string;
  closed_start?: ClosedStart;
  placement_prepared?: boolean;
  @format("date-time") placement_stopped_at?: string;
  placement_cleaning_up?: string;
  @format("date-time") placement_deadline?: string;
  lent_create_settled?: boolean;
  unfreeze_ack?: boolean;
}

// --- Logs ---

model RunnerLogsRequest {
  ...RequestHeader;
  after: uint64;
}

model RunnerLogsReply {
  ...ReplyHeader;
  logs: LogLine[];
  cursor: uint64;
  expired: boolean;
  log_state?: LogState | null;
}

// --- Job start & placement ---

model RunnerStartRequest {
  ...RequestHeader;
  after?: uint64;
  job?: unknown;
  @doc("Base64 gzip job tree; stored by content identity. Complete irpc message is limited to 16 MiB.")
  archive?: string | null;
  image_reservation?: string;
  admission?: unknown;
  images?: unknown;
  size?: unknown;
  model_dispatch_instance?: string;
  @format("date-time") start_confirm_deadline?: string;
  start_confirm_window?: string;
  start_confirmation_instance?: string;
  placement_prepare_instance?: string;
  @format("date-time") placement_prepare_until?: string;
  placement_grant?: PlacementGrant;
}

// --- Image inventory, pruning & claims ---

model RunnerImageRequest {
  ...RequestHeader;
  after?: uint64;
  job?: unknown;
  archive?: string | null;
  image_reservation?: string;
  acknowledged?: uint64;
  images?: unknown;
  build_cursors?: Record<uint64>;
  protected_images?: string[];
  image_ids?: string[];
  min_age_s?: uint64;
  dangling?: boolean;
  coverage?: Sequence | null;
  claim_coverage?: Sequence;
  retained_claims?: Record<Sequence>;
}

model RunnerImageReply {
  ...ReplyHeader;
  not_accepted?: boolean;
  image_check?: unknown;
  build_records?: [string, LogLine[]][];
  claim_coverage?: Sequence;
  coverage?: Sequence | null;
  image_plan?: unknown | null;
  image_ids?: string[];
  image_inventory?: unknown | null;
  adopt_report?: unknown | null;
}

// --- Fleet updates & restart ---

model RunnerStageUpdateRequest {
  ...RequestHeader;
  update_version: string;
  @doc("Base64-encoded verified wrqd release .tar.gz bundle.")
  update_bundle: string;
}

model RunnerControlReply {
  ...ReplyHeader;
}

// --- Operations ---

@route("/info") @post op info(@body body: RunnerInfoRequest): RunnerInfoReply;
@route("/cpu-load") @post op cpuLoad(@body body: RunnerInfoRequest): RunnerInfoReply;

@route("/poll") @post op poll(@body body: JobControlRequest): JobControlReply;
@route("/recover") @post op recover(@body body: JobControlRequest): JobControlReply;
@doc("Close start permission for an exact attempt on the owning runner instance, then verify its state without stopping it.")
@route("/close-start") @post op closeStart(@body body: JobControlRequest): JobControlReply;
@route("/cancel") @post op cancel(@body body: JobControlRequest): JobControlReply;
@route("/retain") @post op retain(@body body: JobControlRequest): JobControlReply;
@route("/pause") @post op pause(@body body: JobControlRequest): JobControlReply;
@route("/freeze") @post op freeze(@body body: JobControlRequest): JobControlReply;
@route("/unfreeze") @post op unfreeze(@body body: JobControlRequest): JobControlReply;
@route("/load-freeze") @post op loadFreeze(@body body: JobControlRequest): JobControlReply;
@route("/load-thaw") @post op loadThaw(@body body: JobControlRequest): JobControlReply;
@route("/move-cpuset") @post op moveCpuset(@body body: JobControlRequest): JobControlReply;
@route("/checkpoint") @post op checkpoint(@body body: JobControlRequest): JobControlReply;

@route("/logs") @post op logs(@body body: RunnerLogsRequest): RunnerLogsReply;
@route("/log-check") @post op logCheck(@body body: RunnerLogsRequest): RunnerLogsReply;

@route("/start") @post op start(@body body: RunnerStartRequest): JobControlReply;
@route("/settlement-leased-start") @post op leasedStart(@body body: RunnerStartRequest): JobControlReply;
@route("/placement-prepare") @post op placementPrepare(@body body: RunnerStartRequest): JobControlReply;
@doc("Authorize execution of a prepared attempt with the journaled grant; does not create containers.")
@route("/placement-launch") @post op placementLaunch(@body body: RunnerStartRequest): JobControlReply;
@route("/placement-renew") @post op placementRenew(@body body: RunnerStartRequest): JobControlReply;
@doc("Start a model attempt on the named host and instance unless its start permission has been closed.")
@route("/model-start") @post op modelStart(@body body: RunnerStartRequest): JobControlReply;
@route("/fenced-start") @post op fencedStart(@body body: RunnerStartRequest): JobControlReply;
@route("/claimed-start") @post op claimedStart(@body body: RunnerStartRequest): JobControlReply;
@route("/fenced-claimed-start") @post op fencedClaimedStart(@body body: RunnerStartRequest): JobControlReply;

@route("/image-check") @post op imageCheck(@body body: RunnerImageRequest): RunnerImageReply;
@route("/fenced-image-check") @post op fencedImageCheck(@body body: RunnerImageRequest): RunnerImageReply;
@route("/discard-image-claim") @post op discardImageClaim(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-inventory") @post op imagesInventory(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-plan") @post op imagesPlan(@body body: RunnerImageRequest): RunnerImageReply;
@route("/adopt-unlabelled") @post op adoptUnlabelled(@body body: RunnerImageRequest): RunnerImageReply;
@route("/adopt-unlabelled-host") @post op adoptUnlabelledHost(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-base-plan") @post op imagesBasePlan(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-base-select") @post op imagesBaseSelect(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-base-apply") @post op imagesBaseApply(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-base-ack") @post op imagesBaseAck(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-base-clear") @post op imagesBaseClear(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-base-clear-intake") @post op imagesBaseClearIntake(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-bind") @post op imagesBind(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-reserve-bound") @post op imagesReserveBound(@body body: RunnerImageRequest): RunnerImageReply;
@route("/images-release-known") @post op imagesReleaseKnown(@body body: RunnerImageRequest): RunnerImageReply;
@route("/stage-update") @post op stageUpdate(@body body: RunnerStageUpdateRequest): RunnerControlReply;
@route("/restart") @post op restart(@body body: RequestHeader): RunnerControlReply;
