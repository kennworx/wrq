//! Chooses a group resize or starts draining excess hosts.
//! Accounts for unenrolled instances so a resize cannot shrink blindly.

use super::{enrolled_in_group, ElasticReconcileEvent, GroupCloudAction};
use crate::{
    cloud_provider::CloudInstance, enrollment::ElasticHostPhase, pool_config::ElasticGroupConfig,
    runner_quic::QuicRunnerHub, Manager, Store,
};
use std::sync::Arc;
use wrq_core::UnixMillis;

pub(super) fn plan_sizing_action<S: Store>(
    coordinator: &mut Manager<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &ElasticGroupConfig,
    instances: &[CloudInstance],
    now: UnixMillis,
    events: &mut Vec<ElasticReconcileEvent>,
) -> Option<GroupCloudAction> {
    let target = coordinator
        .evaluate_elastic_dry_run(now.as_millis())
        .into_iter()
        .find(|t| t.group == group.name)?;
    // Count all managed instances occupying MIG slots so resize never shrinks a MIG blindly.
    let mig_total = u32::try_from(instances.len()).unwrap_or(u32::MAX);
    let enrolled_live = u32::try_from(
        enrolled_in_group(coordinator, &group.name)
            .into_iter()
            .filter(|(_, p)| matches!(p, ElasticHostPhase::Serving | ElasticHostPhase::Draining))
            .count(),
    )
    .unwrap_or(u32::MAX);
    let booting_unenrolled = mig_total.saturating_sub(enrolled_live);

    if target.desired_hosts > target.serving_hosts {
        let additional_needed = target.desired_hosts.saturating_sub(target.serving_hosts);
        if additional_needed > booting_unenrolled {
            let desired_capped = target.desired_hosts.min(group.max_hosts);
            if desired_capped > mig_total.max(target.serving_hosts) {
                return Some(GroupCloudAction::Create {
                    desired_size: desired_capped,
                });
            }
        }
    } else if target.desired_hosts < target.serving_hosts {
        let excess = (target.serving_hosts - target.desired_hosts) as usize;
        let force_cap_shrink = target.reason == "max_hosts";
        let candidates = coordinator.elastic_dry_run.drain_candidates(
            &group.name,
            &coordinator.state.enrolled_hosts,
            group.idle_secs,
            force_cap_shrink,
            now.as_millis(),
        );
        for host in candidates.into_iter().take(excess) {
            if coordinator.start_drain_host(hub, &host).is_ok() {
                events.push(ElasticReconcileEvent::DrainedHost {
                    group: group.name.clone(),
                    host,
                });
            }
        }
    }
    None
}
