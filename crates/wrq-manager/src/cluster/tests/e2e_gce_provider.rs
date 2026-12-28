//! Real Google Compute Engine Managed Instance Group e2e test (excluded from `just ci gate`;
//! run explicitly with `just e2e` when `WRQ_E2E_GCE_*` environment variables are configured).

use crate::{
    cloud_provider::CloudProvider, gce_provider::GceProvider, pool_config::ElasticGroupConfig,
};
use std::path::PathBuf;
use wrq_core::{HostConfig, JobKind};

#[test]
fn gce_mig_list_real_cloud() {
    let (Ok(project), Ok(zone), Ok(mig), Ok(creds)) = (
        std::env::var("WRQ_E2E_GCE_PROJECT"),
        std::env::var("WRQ_E2E_GCE_ZONE"),
        std::env::var("WRQ_E2E_GCE_MIG"),
        std::env::var("WRQ_E2E_GCE_CREDENTIALS"),
    ) else {
        eprintln!(
            "skipping e2e GCE test: set WRQ_E2E_GCE_PROJECT, WRQ_E2E_GCE_ZONE, WRQ_E2E_GCE_MIG, and WRQ_E2E_GCE_CREDENTIALS"
        );
        return;
    };
    let host_template = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let group = ElasticGroupConfig {
        name: "e2e-gce".into(),
        provider: "gce".into(),
        project,
        zone: zone.clone(),
        zones: vec![zone],
        instance_group: mig,
        instance_template: None,
        provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
        platform: "linux/amd64".into(),
        host_template,
        kinds: vec![JobKind::Container],
        min_hosts: 0,
        max_hosts: 1,
        scale_out_after_secs: 60,
        idle_secs: 300,
        max_host_hours_per_day: 24,
        credentials_file: Some(PathBuf::from(creds)),
    };
    let provider = GceProvider::new();
    let instances = provider.list(&group).expect("GCE listManagedInstances");
    eprintln!("e2e GCE MIG listed {} instance(s)", instances.len());
}
