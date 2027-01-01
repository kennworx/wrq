//! Relational shape of the stored coordinator state, excluding separately stored jobs.

use crate::relational::{
    Shape,
    Shape::{Bool, Either, List, Map, Object, Real, Text, Tuple, I64, U64},
};

const TEXTS: Shape = List(&Text);
const UINTS: Shape = List(&U64);
const DURATION: Shape = Object(&[("secs", U64), ("nanos", U64)]);
const DURATION_HISTORY: Shape = Object(&[
    ("next", U64),
    (
        "names",
        Map(&Object(&[("updated", U64), ("durations", List(&DURATION))])),
    ),
]);

pub(crate) const STATE: Shape = Object(&[
    ("duration_history", DURATION_HISTORY),
    ("pool", POOL),
    ("ledger", LEDGER),
    (
        "ci_handles",
        Map(&Object(&[
            ("job", Text),
            ("last_seen_ms", U64),
            ("poll_withdrawn", Bool),
        ])),
    ),
    ("enrolled_hosts", Object(&[("hosts", Map(&ENROLLED_HOST))])),
    ("legacy_ci", Either(&[Text, Object(&[("Named", Text)])])),
    ("peer_executor", PEER_EXECUTOR),
    ("peer_owner", Object(&[("jobs", Map(&OWNER_JOB))])),
]);

const QUEUE_HOLD: Shape = Object(&[("since_ms", U64), ("reason", Text)]);
const POOL: Shape = Object(&[
    ("hosts", Map(&POOL_HOST)),
    ("volume_margin", U64),
    (
        "retired_placements",
        Map(&Object(&[
            ("host", Text),
            ("instance", Text),
            ("deadline_ms", U64),
        ])),
    ),
    ("waiting", List(&POOL_JOB)),
    ("pending_starts", Map(&Tuple(&[POOL_JOB, Bool]))),
    ("fifo", Map(&U64)),
    ("next_fifo", U64),
    ("first", TEXTS),
    ("critical", TEXTS),
    ("held", TEXTS),
    ("queue_hold", QUEUE_HOLD),
    ("deploy_hold", QUEUE_HOLD),
    (
        "contacts",
        Map(&Object(&[("last_seen_ms", U64), ("state", HOST_STATE)])),
    ),
    ("draining", TEXTS),
    ("update", UPDATE_CONFIG),
    ("runner_versions", Map(&Text)),
]);

const HOST_STATE_SINCE: Shape = Object(&[("since_ms", U64)]);
const HOST_STATE: Shape = Either(&[
    Text,
    Object(&[("Silent", HOST_STATE_SINCE), ("Down", HOST_STATE_SINCE)]),
]);
const POOL_HOST: Shape = Object(&[
    ("name", Text),
    ("context", Text),
    ("container", Text),
    ("platform", Text),
    ("kinds", TEXTS),
    (
        "accept",
        Object(&[
            ("projects", TEXTS),
            ("jobs", TEXTS),
            ("kinds", TEXTS),
            ("repositories", TEXTS),
            ("actors", TEXTS),
            ("branches", TEXTS),
            ("events", TEXTS),
        ]),
    ),
    ("ledger", LEDGER),
    ("volumes", TEXTS),
    ("available", Bool),
]);
const POOL_JOB: Shape = Object(&[
    (
        "request",
        Object(&[
            ("id", Text),
            ("kind", Text),
            ("priority", I64),
            ("cpus", U64),
            ("memory_mib", U64),
            ("size", Text),
        ]),
    ),
    ("name", Text),
    (
        "source",
        Object(&[
            ("project", Text),
            ("branch", Text),
            ("repository", Text),
            (
                "forge",
                Object(&[
                    ("forge", Text),
                    ("forge_name", Text),
                    ("job_named", Bool),
                    ("repository", Text),
                    ("actor", Text),
                    ("event", Text),
                    ("ref", Text),
                ]),
            ),
        ]),
    ),
    ("platforms", TEXTS),
    ("volumes", TEXTS),
    ("pinned", Text),
    ("requires_privileged", Bool),
    ("tmpfs_mib", U64),
    ("log_reserve_mib", U64),
    ("ci", Bool),
]);

const LEDGER: Shape = Object(&[
    ("config", LEDGER_CONFIG),
    ("waiting", List(&WAITING)),
    ("running", List(&ADMISSION)),
    ("frozen", List(&FROZEN)),
    ("next_seq", U64),
    ("memory_holds", Map(&U64)),
    ("queue_hold", QUEUE_HOLD),
    ("deploy_hold", QUEUE_HOLD),
    ("deploy_hold_limit_minutes", U64),
    ("pool_starts", Map(&Tuple(&[U64, Bool]))),
    ("pool_granted_at", Map(&U64)),
    (
        "start_confirm_deadlines",
        Map(&Object(&[
            ("waiting", WAITING),
            ("deadline_ms", U64),
            ("secs", U64),
        ])),
    ),
    ("ramp_starts_before_reclaim", Map(&U64)),
    ("tests_reclaimed_at", Map(&U64)),
    ("load_freeze_order", Map(&U64)),
    ("tests_entry_order", Map(&U64)),
    ("direct_lent_starts", TEXTS),
    ("brake_held_ms", U64),
    ("brake_held_admissions", U64),
    ("last_overbooked_ms", U64),
    ("last_lent_overbooked_ms", U64),
    ("overbooked_admissions", U64),
    ("overbooked_ms", U64),
    (
        "topology",
        Object(&[("source", Text), ("cpus", List(&TOPOLOGY_ENTRY))]),
    ),
    ("rounding_notices", Map(&Text)),
    ("reclaims", U64),
    ("failed_reclaims", U64),
    ("freezes", U64),
]);

const WAITING: Shape = Object(&[
    ("first", Bool),
    ("critical", Bool),
    ("id", Text),
    ("name", Text),
    ("side", Text),
    ("priority", I64),
    ("seq", U64),
    (
        "demand",
        Object(&[
            (
                "Declared",
                Object(&[("cpus", U64), ("memory_mib", U64), ("tmpfs_mib", U64)]),
            ),
            ("Sized", Text),
            (
                "SizedMemory",
                Object(&[("size", Text), ("memory_mib", U64)]),
            ),
            (
                "Checkpointed",
                Object(&[("size", Text), ("cpus", U64), ("memory_mib", U64)]),
            ),
        ]),
    ),
    ("held", Bool),
    ("no_lend", Bool),
    ("log_reserve_mib", U64),
]);
const ADMISSION: Shape = Object(&[
    ("id", Text),
    ("cpus", UINTS),
    ("cpu_rounded_from", U64),
    ("borrowed", UINTS),
    ("memory_mib", U64),
    ("tmpfs_mib", U64),
    ("log_reserve_mib", U64),
    ("tools_max_bytes", U64),
    (
        "tests_pool",
        Object(&[
            ("ids", UINTS),
            ("cpus", U64),
            ("mode", Text),
            ("lent", Bool),
        ]),
    ),
]);
const FROZEN: Shape = Object(&[
    ("admission", ADMISSION),
    ("thaw", Bool),
    ("pause_confirmed", Bool),
    ("overload", Bool),
    ("load_pct", Real),
    ("load_hold_since_ms", U64),
    ("load_thaw_requested", Bool),
    ("load_runner", Text),
    ("withdrawing", Bool),
]);

const TOPOLOGY_ENTRY: Shape = Object(&[
    ("id", U64),
    ("kind", Text),
    ("core_id", U64),
    ("siblings", UINTS),
]);
const UPDATE_CONFIG: Shape = Object(&[
    ("source", Text),
    ("repository", Text),
    ("branch", Text),
    ("token_file", Text),
    ("fetch_token_file", Text),
    ("gate_context", Text),
    ("interval_secs", U64),
    ("autoupdate", Bool),
    ("autoupdate_max_failures", U64),
    ("health_secs", U64),
]);
const SIZE_SPEC: Shape = Object(&[
    ("cpus", U64),
    ("memory_mib", U64),
    ("time_cap_secs", U64),
    ("may_borrow", Bool),
    ("disk_cap_mib", U64),
]);

// Both host-config codecs save numeric durations; the ledger codec additionally splits forge
// maps and load policy and adds a marker to the tests pool. Enrollment retains the tagged forges.
macro_rules! host_config {
    ($($extra:expr),+ $(,)?) => {
        Object(&[
            ("allow_privileged", Bool),
            ("recovery_parallelism", U64),
            ("tla_cpus", UINTS),
            ("general_cpus", UINTS),
            ("topology", List(&TOPOLOGY_ENTRY)),
            ("cpu_policy", Text),
            ("cpu_mix", Bool),
            ("cpu_jobs", Map(&Text)),
            ("total_memory_mib", U64),
            ("reserve_memory_mib", U64),
            ("sizes", Object(&[("small", SIZE_SPEC), ("medium", SIZE_SPEC), ("big", SIZE_SPEC)])),
            ("tla", Object(&[
                ("refuse_run", Bool),
                ("max_bytes", U64),
                ("max_entries", U64),
                ("history_factor", U64),
                ("tlx_rev", Text),
                ("jar_version", Text),
            ])),
            ("contact", Object(&[("silent_after_secs", U64), ("down_after_secs", U64), ("lost_grace_secs", U64)])),
            ("history", Object(&[("keep_runs", U64), ("max_disk_mib", U64)])),
            ("disk", Object(&[
                ("min_free_mib", U64),
                ("min_free_percent", U64),
                ("device", Text),
                ("daily_write_warn", U64),
                ("storage_mounts", List(&Object(&[("host", Text), ("container", Text)]))),
            ])),
            ("metrics", Object(&[("raw_days", U64), ("rollup_days", U64)])),
            ("retention", Object(&[("attempts", U64), ("archives", U64)])),
            ("storage", Object(&[("scratch_dir", Text), ("shared_volumes", TEXTS)])),
            ("logs", Object(&[("dir", Text)])),
            ("tools", Object(&[("max_size_bytes", U64)])),
            ("image_keep_versions", U64),
            ("image_keep_base_versions", U64),
            ("image_sweep_interval_secs", U64),
            ("image_count_warn", U64),
            ("image_inspect_batch", U64),
            ("image_job_min_age_secs", U64),
            ("image_prepared_min_age_secs", U64),
            ("image_teardown_grace_secs", U64),
            ("build", Object(&[("cpus", U64), ("memory_mib", U64)])),
            ("manager_credential_file", Text),
            ("update", UPDATE_CONFIG),
            ("container_memory_cap_mib", U64),
            ("exclusive_container_memory_cap_mib", U64),
            ("may_borrow_tla", Bool),
            ("borrow_tla_max_cpus", U64),
            ("admit_by_history", ADMIT_BY_HISTORY),
            ("admission", Object(&[("after_ms", U64), ("max_ms", U64)])),
            ("lend_tla_as_pool", Bool),
            ("lend_ci_as_pool", Bool),
            ("freeze_on_overload", Bool),
            ("overload_freeze", Object(&[
                ("window_secs", U64),
                ("live_percent", U64),
                ("freeze_percent", U64),
                ("unfreeze_percent", U64),
            ])),
            $($extra,)+
        ])
    };
}

const ADMIT_BY_HISTORY: Shape = Object(&[
    ("cpu", Bool),
    ("cpu_profile", Bool),
    ("cpu_profile_horizon_secs", U64),
    ("memory", Bool),
    ("cpu_percentile", Text),
    ("cpu_history_attempts", U64),
    ("cpu_min_attempts", U64),
    ("cpu_live_window_secs", U64),
    ("contention_host_pct", U64),
    ("contention_pool_load_pct", U64),
    ("contention_container_pct", U64),
]);
const LEDGER_CONFIG: Shape = host_config![
    ("tests_pool", Object(&[("cpus", UINTS), ("mode", Text)])),
    ("forges", Map(&FORGEJO)),
    ("saved_github_forges", Map(&Object(&[("github", GITHUB)]))),
    ("saved_gitlab_forges", Map(&Object(&[("gitlab", GITLAB)]))),
    ("saved_gitea_forges", Map(&Object(&[("gitea", GITEA)]))),
    (
        "admit_by_load",
        Object(&[
            ("enabled", Bool),
            ("hold_pressure_pct", U64),
            ("resume_pressure_pct", U64),
            ("settle_secs", U64),
        ]),
    ),
    (
        "saved_load_policy",
        Object(&[
            ("admit_below_load_pct", U64),
            ("target_load_pct", U64),
            ("contention_max_share", Real),
        ]),
    ),
    ("saved_start_confirm_secs", U64),
    ("saved_ramp_max_secs", U64),
    ("saved_reserve_after_secs", U64),
    ("saved_warmup_secs", U64),
];
const ENROLLED_HOST: Shape = Object(&[
    ("host", Text),
    ("group", Text),
    ("endpoint_id", Text),
    ("platform", Text),
    ("kinds", TEXTS),
    ("host_config", ENROLLED_CONFIG),
    ("enrolled_at_secs", U64),
    ("departed", Bool),
    ("phase", Text),
]);
const ENROLLED_CONFIG: Shape = host_config![
    ("tests_pool", Object(&[("cpus", UINTS)])),
    ("forges", Map(&ENROLLED_FORGE)),
    (
        "admit_by_load",
        Object(&[
            ("enabled", Bool),
            ("hold_pressure_pct", U64),
            ("resume_pressure_pct", U64),
            ("admit_below_load_pct", U64),
            ("target_load_pct", U64),
            ("contention_max_share", Real),
            ("settle_secs", U64),
            ("ramp_max_secs", U64),
            ("start_confirm_secs", U64),
            ("reserve_after_secs", U64),
            ("warmup_secs", U64),
        ]),
    ),
];

macro_rules! forge_config {
    ($($extra:expr),+ $(,)?) => {
        Object(&[
            ("api_url", Text),
            ("job_label", Text),
            ("cpu_values", UINTS),
            ("memory_values_gib", UINTS),
            ("default_cpus", U64),
            ("default_memory_gib", U64),
            ("image", Text),
            ("network", Text),
            ("extra_hosts", TEXTS),
            ("ca_file", Text),
            ("valid_volumes", TEXTS),
            ("ci_cap_secs", U64),
            ("grace_secs", U64),
            ("freeze_cap_secs", U64),
            ("poll_interval_secs", U64),
            $($extra,)+
        ])
    };
}
const FORGEJO: Shape = forge_config![
    ("scope", Text),
    ("repositories", TEXTS),
    ("freeze_ready", TEXTS),
    ("token_file", Text),
    ("priority", I64),
    ("registration_file", Text),
    ("registration_secret", Text),
    ("config_dir", Text),
    ("docker_socket", Text),
    ("job_image", Text),
];
const GITHUB: Shape = forge_config![
    (
        "auth",
        Object(&[
            ("token_file", Text),
            (
                "app",
                Object(&[
                    ("app_id", U64),
                    ("installation_id", U64),
                    ("app_key_file", Text)
                ]),
            ),
        ]),
    ),
    (
        "scope",
        Object(&[("repositories", TEXTS), ("organization", Text)])
    ),
    ("runner_group_id", U64),
    ("reuse_registration", Bool),
    ("kvm_image", Text),
    ("accept_actors", TEXTS),
    ("accept_branches", TEXTS),
];
const GITLAB: Shape = forge_config![
    ("token_file", Text),
    ("scope", Object(&[("projects", TEXTS), ("group", Text)])),
    ("default_job_image", Text),
    ("accept_actors", TEXTS),
    ("accept_branches", TEXTS),
    ("accept_events", TEXTS),
];
const GITEA: Shape = forge_config![
    ("token_file", Text),
    ("job_image", Text),
    ("reuse_registration", Bool),
];
const ENROLLED_FORGE: Shape = Either(&[
    Object(&[("github", GITHUB), ("gitlab", GITLAB), ("gitea", GITEA)]),
    FORGEJO,
]);

const PEER_ATTEMPT: Shape = Object(&[("attempt_id", Text), ("lease_id", Text)]);
const PEER_GRANT: Shape = Object(&[("sequence", U64), ("expires_at_ms", U64)]);
const PEER_SOURCE: Shape = Object(&[
    ("project_selector", Text),
    ("job_selector", Text),
    ("privileged", Bool),
    (
        "forge",
        Object(&[
            ("forge", Text),
            ("repository", Text),
            ("actor", Text),
            ("branch", Text),
            ("event", Text),
            ("ref", Text),
        ]),
    ),
]);
const OFFER: Shape = Object(&[
    ("attempt", PEER_ATTEMPT),
    ("grant", PEER_GRANT),
    ("claim_id", Text),
    ("kind", Text),
    ("size", Text),
    ("platform", Text),
    ("cpus", U64),
    ("memory_mib", U64),
    ("source", PEER_SOURCE),
    ("archive_hash", Text),
]);
const OFFER_FACTS: Shape = Object(&[
    ("claim_id", Text),
    ("kind", Text),
    ("size", Text),
    ("platform", Text),
    ("cpus", U64),
    ("memory_mib", U64),
    ("archive_hash", Text),
    ("source", PEER_SOURCE),
]);
const PEER_EXECUTOR: Shape = Object(&[
    ("local_mgr_id", Text),
    ("intake_mode", Text),
    ("placeholders", Map(&PLACEHOLDER)),
    ("attempts", Map(&EXECUTOR_ATTEMPT)),
    ("refusals", Map(&REFUSAL)),
    ("retained_completions", Map(&COMPLETION)),
    ("checkpoint_hosts", Map(&Text)),
]);
const PLACEHOLDER: Shape = Object(&[
    ("placeholder_id", Text),
    ("peer_id", Text),
    ("peer_name", Text),
    ("entry_id", Text),
    ("project", Text),
    ("job_name", Text),
    ("branch", Text),
    ("kind", Text),
    ("platform", Text),
    ("host", Text),
    ("cpus", U64),
    ("memory_mib", U64),
    ("timeout_secs", U64),
    ("stage", Text),
    ("claim_id", Text),
    ("attempt", PEER_ATTEMPT),
    ("claimed_at_ms", U64),
    ("cpu_ids", UINTS),
]);
const EXECUTOR_ATTEMPT: Shape = Object(&[
    ("owner_id", Text),
    ("attempt", PEER_ATTEMPT),
    ("placeholder_id", Text),
    ("host_id", Text),
    ("local_host", Text),
    ("state", Text),
    ("held_grant", PEER_GRANT),
    ("timeout_secs", U64),
    ("max_expires_at_ms", U64),
    ("facts", OFFER_FACTS),
    ("outcome", Text),
    (
        "restricted_job",
        Object(&[
            ("image", Text),
            ("command", TEXTS),
            ("environment", Map(&Text)),
            (
                "scratch_mounts",
                List(&Object(&[("source", Text), ("target", Text)])),
            ),
            ("cpus", U64),
            ("memory_mib", U64),
            ("timeout_secs", U64),
        ]),
    ),
]);
const REFUSAL: Shape = Object(&[
    ("owner_id", Text),
    ("attempt", PEER_ATTEMPT),
    ("reason", Text),
    ("decision_grant", PEER_GRANT),
    ("facts", OFFER_FACTS),
]);
const COMPLETION: Shape = Object(&[
    ("owner_id", Text),
    (
        "request",
        Object(&[
            ("attempt", PEER_ATTEMPT),
            ("grant", PEER_GRANT),
            ("outcome", Text),
            ("exit_code", I64),
            ("log_blob_hash", Text),
            ("log_blob_bytes", U64),
        ]),
    ),
    ("log_blob_path", Text),
    ("finished_at_ms", U64),
]);

const OWNER_JOB: Shape = Object(&[
    ("job_id", Text),
    ("phase", OWNER_PHASE),
    (
        "timed_out_attempts",
        List(&Object(&[
            ("peer_id", Text),
            ("attempt", PEER_ATTEMPT),
            ("issued_grants", List(&PEER_GRANT)),
            ("kind", Text),
            ("host_id", Text),
        ])),
    ),
    ("next_epoch", U64),
    (
        "checkpoint_pin",
        Object(&[("peer_id", Text), ("host_id", Text)]),
    ),
]);
// The internal phase tag is emitted alongside the fields of the selected variant.
const OWNER_PHASE: Shape = Object(&[
    ("phase", Text),
    ("peer_id", Text),
    ("claim_id", Text),
    ("attempt", PEER_ATTEMPT),
    ("host_id", Text),
    ("offer", OFFER),
    ("archive_path", Text),
    ("max_expires_at_ms", U64),
    ("issued_grants", List(&PEER_GRANT)),
    ("last_issued_deadline_ms", U64),
    ("acked_deadline_ms", U64),
    ("cancelling", Bool),
    ("next_renew_ms", U64),
    ("outcome", Text),
    ("exit_code", I64),
]);
