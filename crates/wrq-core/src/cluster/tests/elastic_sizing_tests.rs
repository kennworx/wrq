use crate::{
    size_elastic_group, ElasticDemandJob, ElasticGroupPolicy, ElasticGroupSnapshot,
    ElasticSizingReason, HostConfig, JobKind,
};
use proptest::prelude::*;

fn sample_policy() -> ElasticGroupPolicy {
    let template = HostConfig::parse(
        "[cpus]\ntla = [0, 1]\ngeneral = [2, 3, 4, 5]\n[memory]\ntotal = \"8GiB\"\nreserve = \"2GiB\"\n",
    )
    .unwrap();
    ElasticGroupPolicy::from_host_config(
        0,
        4,
        60,
        300,
        24,
        "linux/amd64".into(),
        vec![JobKind::Container],
        &template,
    )
}

fn container_job(cpus: u32, memory_mib: u64, wait_secs: u64) -> ElasticDemandJob {
    ElasticDemandJob {
        kind: JobKind::Container,
        platforms: Some(vec!["linux/amd64".into()]),
        cpus,
        memory_mib,
        requires_privileged: false,
        pinned: false,
        wait_secs,
    }
}

#[test]
fn scales_out_on_unmet_demand_past_threshold_and_clamps_to_max() {
    let policy = sample_policy();
    // Waiting jobs younger than scale_out_after_secs do not trigger scale-out.
    let young = vec![container_job(2, 1024, 59), container_job(2, 1024, 10)];
    let snap = ElasticGroupSnapshot::default();
    let d0 = size_elastic_group(&policy, &snap, &young);
    assert_eq!(d0.desired_hosts, 0);
    assert_eq!(d0.unmet_jobs, 0);
    assert_eq!(d0.reason, ElasticSizingReason::Steady);
    assert_eq!(d0.reason.as_str(), "steady");

    // 3 jobs x 2 CPUs = 6 general CPUs on a 4-CPU template => needs 2 hosts.
    let aged = vec![
        container_job(2, 1024, 60),
        container_job(2, 1024, 90),
        container_job(2, 1024, 120),
    ];
    let d1 = size_elastic_group(&policy, &snap, &aged);
    assert_eq!(d1.desired_hosts, 2);
    assert_eq!(d1.unmet_jobs, 3);
    assert_eq!(d1.additional_hosts_needed, 2);
    assert!(!d1.spending_cap_reached);
    assert_eq!(d1.reason, ElasticSizingReason::UnmetDemand);
    assert_eq!(d1.reason.as_str(), "unmet_demand");

    // Heavy burst clamps to max_hosts (4).
    let burst: Vec<_> = (0..12).map(|_| container_job(4, 2048, 120)).collect();
    let d2 = size_elastic_group(&policy, &snap, &burst);
    assert_eq!(d2.desired_hosts, 4);
    assert_eq!(d2.unmet_jobs, 12);
    assert_eq!(d2.reason, ElasticSizingReason::UnmetDemand);

    // Already at max_hosts with demand stays Steady.
    let at_max = ElasticGroupSnapshot {
        serving_hosts: 4,
        ..Default::default()
    };
    let d3 = size_elastic_group(&policy, &at_max, &aged);
    assert_eq!(d3.desired_hosts, 4);
    assert_eq!(d3.reason, ElasticSizingReason::Steady);
}

#[test]
fn filters_ineligible_jobs_and_handles_tla_and_memory_packing() {
    let mut policy = sample_policy();
    policy.kinds = vec![JobKind::Container, JobKind::Tla];

    let mut wrong_platform = container_job(1, 512, 120);
    wrong_platform.platforms = Some(vec!["linux/arm64".into()]);
    let mut privileged = container_job(1, 512, 120);
    privileged.requires_privileged = true;
    let mut pinned = container_job(1, 512, 120);
    pinned.pinned = true;
    let too_big_cpu = container_job(8, 512, 120);
    let too_big_mem = container_job(1, 10_000, 120);
    let wrong_kind = ElasticDemandJob {
        kind: JobKind::Quint,
        platforms: None,
        cpus: 1,
        memory_mib: 512,
        requires_privileged: false,
        pinned: false,
        wait_secs: 120,
    };

    let d0 = size_elastic_group(
        &policy,
        &ElasticGroupSnapshot::default(),
        &[
            wrong_platform,
            privileged,
            pinned,
            too_big_cpu,
            too_big_mem,
            wrong_kind,
        ],
    );
    assert_eq!(d0.unmet_jobs, 0);
    assert_eq!(d0.desired_hosts, 0);

    // 3 TLA jobs x 2 TLA CPUs on 2-TLA-CPU template => 3 hosts.
    let tla_jobs: Vec<_> = (0..3)
        .map(|_| ElasticDemandJob {
            kind: JobKind::Tla,
            platforms: None,
            cpus: 2,
            memory_mib: 1024,
            requires_privileged: false,
            pinned: false,
            wait_secs: 100,
        })
        .collect();
    let d_tla = size_elastic_group(&policy, &ElasticGroupSnapshot::default(), &tla_jobs);
    assert_eq!(d_tla.unmet_jobs, 3);
    assert_eq!(d_tla.desired_hosts, 3);

    // Memory-bound packing: 3 jobs x 4096 MiB = 12288 MiB on 6144 MiB usable => 2 hosts.
    let mem_jobs = vec![
        container_job(1, 4096, 100),
        container_job(1, 4096, 100),
        container_job(1, 4096, 100),
    ];
    let d_mem = size_elastic_group(&policy, &ElasticGroupSnapshot::default(), &mem_jobs);
    assert_eq!(d_mem.desired_hosts, 2);
}

#[test]
fn enforces_spending_cap_min_hosts_and_idle_scale_in() {
    let mut policy = sample_policy();
    policy.min_hosts = 1;
    policy.max_hosts = 4;
    policy.max_host_hours_per_day = 10;

    // Below min_hosts with cap remaining => scales up to min_hosts.
    let d_min = size_elastic_group(&policy, &ElasticGroupSnapshot::default(), &[]);
    assert_eq!(d_min.desired_hosts, 1);
    assert_eq!(d_min.reason, ElasticSizingReason::MinHosts);
    assert_eq!(d_min.reason.as_str(), "min_hosts");

    // Spending cap reached blocks scale-out both for unmet demand and min_hosts.
    let capped = ElasticGroupSnapshot {
        serving_hosts: 0,
        host_seconds_used_today: 10 * 3600,
        ..Default::default()
    };
    let d_cap_min = size_elastic_group(&policy, &capped, &[]);
    assert_eq!(d_cap_min.desired_hosts, 0);
    assert!(d_cap_min.spending_cap_reached);
    assert_eq!(d_cap_min.reason, ElasticSizingReason::SpendingCap);
    assert_eq!(d_cap_min.reason.as_str(), "spending_cap");

    let d_cap_demand = size_elastic_group(&policy, &capped, &[container_job(2, 1024, 120)]);
    assert_eq!(d_cap_demand.desired_hosts, 0);
    assert!(d_cap_demand.spending_cap_reached);
    assert_eq!(d_cap_demand.reason, ElasticSizingReason::SpendingCap);

    // Idle scale-in shrinks only idle hosts past threshold and respects min_hosts.
    let idle_snap = ElasticGroupSnapshot {
        serving_hosts: 3,
        idle_hosts_past_threshold: 3,
        ..Default::default()
    };
    let d_shrink = size_elastic_group(&policy, &idle_snap, &[]);
    assert_eq!(d_shrink.desired_hosts, 1);
    assert_eq!(d_shrink.reason, ElasticSizingReason::IdleScaleIn);
    assert_eq!(d_shrink.reason.as_str(), "idle_scale_in");

    // Lowering max_hosts below serving_hosts reports MaxHosts (both with and without demand).
    let over_max = ElasticGroupSnapshot {
        serving_hosts: 6,
        idle_hosts_past_threshold: 0,
        host_seconds_used_today: 10 * 3600,
    };
    let d_over_demand = size_elastic_group(&policy, &over_max, &[container_job(2, 1024, 120)]);
    assert_eq!(d_over_demand.desired_hosts, 4);
    assert_eq!(d_over_demand.reason, ElasticSizingReason::MaxHosts);
    assert_eq!(d_over_demand.reason.as_str(), "max_hosts");

    let d_over_idle = size_elastic_group(&policy, &over_max, &[]);
    assert_eq!(d_over_idle.desired_hosts, 4);
    assert_eq!(d_over_idle.reason, ElasticSizingReason::MaxHosts);

    // At max_hosts with cap reached and demand reports Steady (not SpendingCap).
    let at_max_capped = ElasticGroupSnapshot {
        serving_hosts: 4,
        idle_hosts_past_threshold: 0,
        host_seconds_used_today: 10 * 3600,
    };
    let d_at_max_capped =
        size_elastic_group(&policy, &at_max_capped, &[container_job(2, 1024, 120)]);
    assert_eq!(d_at_max_capped.desired_hosts, 4);
    assert_eq!(d_at_max_capped.reason, ElasticSizingReason::Steady);
}

#[test]
fn degenerate_policy_bounds_and_zero_capacity_templates_never_panic() {
    let mut policy = sample_policy();
    policy.min_hosts = 5;
    policy.max_hosts = 2;
    let d_inverted = size_elastic_group(&policy, &ElasticGroupSnapshot::default(), &[]);
    assert_eq!(d_inverted.desired_hosts, 2);

    policy.min_hosts = 0;
    policy.max_hosts = 0;
    let d_zero_max = size_elastic_group(
        &policy,
        &ElasticGroupSnapshot::default(),
        &[container_job(2, 1024, 120)],
    );
    assert_eq!(d_zero_max.desired_hosts, 0);
    assert_eq!(d_zero_max.reason, ElasticSizingReason::Steady);

    let mut zero_tpl = sample_policy();
    zero_tpl.template_general_cpus = 0;
    zero_tpl.template_usable_memory_mib = 0;
    let d_zero_tpl = size_elastic_group(
        &zero_tpl,
        &ElasticGroupSnapshot::default(),
        &[container_job(1, 512, 120)],
    );
    assert_eq!(d_zero_tpl.unmet_jobs, 0);
    assert_eq!(d_zero_tpl.desired_hosts, 0);
}

proptest! {
    #[test]
    fn sizing_respects_bounds_cap_and_monotonicity(
        min_hosts in 0u32..=6,
        extra_max in 0u32..=6,
        serving in 0u32..=8,
        idle in 0u32..=8,
        cap_hours in 0u32..=48,
        used_secs in 0u64..=(50 * 3600),
        unmet_count in 0usize..=10,
    ) {
        let max_hosts = min_hosts + extra_max;
        let mut policy = sample_policy();
        policy.min_hosts = min_hosts;
        policy.max_hosts = max_hosts;
        policy.max_host_hours_per_day = cap_hours;

        let snap = ElasticGroupSnapshot {
            serving_hosts: serving,
            idle_hosts_past_threshold: idle,
            host_seconds_used_today: used_secs,
        };
        let jobs: Vec<_> = (0..unmet_count).map(|_| container_job(2, 1024, 120)).collect();
        let decision = size_elastic_group(&policy, &snap, &jobs);

        // Always <= max_hosts.
        prop_assert!(decision.desired_hosts <= max_hosts);
        // If not capped, always >= min_hosts.
        if !decision.spending_cap_reached {
            prop_assert!(decision.desired_hosts >= min_hosts);
        } else {
            // When capped, never scales out above current serving count.
            prop_assert!(decision.desired_hosts <= serving.min(max_hosts));
        }
        // Adding one more unmet job never decreases desired_hosts.
        let mut more_jobs = jobs;
        more_jobs.push(container_job(2, 1024, 120));
        let more = size_elastic_group(&policy, &snap, &more_jobs);
        prop_assert!(more.desired_hosts >= decision.desired_hosts);
    }
}
