use crate::host_config::{ConfigError, ForgejoScope, HostConfig};

include!("host_config_tests/storage_and_build.rs");
include!("host_config_tests/images_and_recovery.rs");
include!("host_config_tests/forges.rs");
include!("host_config_tests/resources.rs");
include!("host_config_tests/retention_and_caps.rs");
include!("host_config_tests/forgejo_and_sizes.rs");
include!("host_config_tests/admission.rs");
