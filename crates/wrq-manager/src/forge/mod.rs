pub(crate) mod bootstrap;
pub(crate) mod forge_adapter;
#[cfg(test)]
#[path = "tests/forge_adapter_tests.rs"]
pub(crate) mod forge_adapter_tests;
pub(crate) mod forge_token;
pub mod forgejo;
pub mod forgejo_check;
#[cfg(test)]
#[path = "tests/forgejo_check_tests.rs"]
pub(crate) mod forgejo_check_tests;
pub(crate) mod forgejo_ci;
#[cfg(test)]
#[path = "tests/forgejo_ci_docker_tests.rs"]
pub(crate) mod forgejo_ci_docker_tests;
#[cfg(test)]
#[path = "tests/forgejo_ci_tests.rs"]
pub(crate) mod forgejo_ci_tests;
pub(crate) mod forgejo_conclusion;
pub mod forgejo_job;
#[cfg(test)]
#[path = "tests/forgejo_job_tests.rs"]
pub(crate) mod forgejo_job_tests;
pub mod forgejo_registration;
#[cfg(test)]
#[path = "tests/forgejo_registration_tests.rs"]
pub(crate) mod forgejo_registration_tests;
#[cfg(test)]
#[path = "tests/forgejo_tests.rs"]
pub(crate) mod forgejo_tests;
pub mod gitea;
#[cfg(test)]
#[path = "tests/gitea_launch_tests.rs"]
pub(crate) mod gitea_launch_tests;
pub mod github;
pub(crate) mod github_launch;
#[cfg(test)]
#[path = "tests/github_launch_tests.rs"]
pub(crate) mod github_launch_tests;
pub mod gitlab;
pub(crate) mod gitlab_launch;
#[cfg(test)]
#[path = "tests/gitlab_launch_tests.rs"]
pub(crate) mod gitlab_launch_tests;
pub(crate) mod gitlab_registry;
#[cfg(test)]
#[path = "tests/gitlab_registry_tests.rs"]
pub(crate) mod gitlab_registry_tests;
mod poll_http;
#[cfg(test)]
#[path = "tests/poll_http_tests.rs"]
mod poll_http_tests;
pub(crate) mod registration;
mod registration_store;
#[cfg(test)]
#[path = "tests/registration_tests.rs"]
mod registration_tests;
