//! What the polls of one round read of Docker once for all of them. A poll used to list its
//! job's containers and inspect each, twice: a number of processes that grew with jobs and
//! containers. A round lists and inspects every container of this runner in two calls, and each
//! poll of the round picks its own from that. The read is made by the first poll that needs it; the
//! others wait for it, and it is bounded. A poll finding nothing of its own in a round makes the
//! calls of its own as before, so a round never hides a container from its job. The usage of the
//! containers is not read here: it is sampled apart from the polls ([`crate::Runner::sample_stats`],
//! ).

use crate::{
    clock::now_unix,
    docker::{self, Container, Docker},
    runner::{detailed_mark, Result},
};
use std::sync::{Arc, OnceLock};
use wrq_core::UnixMillis;

/// The reads of one round of polls, taken when first asked for.
#[derive(Clone)]
pub struct Round {
    instance: String,
    host: String,
    job: Option<String>,
    containers: Arc<OnceLock<Vec<Container>>>,
    started: UnixMillis,
    completed: Arc<OnceLock<UnixMillis>>,
}

impl Round {
    pub(crate) fn new(instance: &str, host: &str) -> Self {
        Self {
            instance: instance.into(),
            host: host.into(),
            job: None,
            containers: Arc::new(OnceLock::new()),
            started: now_unix(),
            completed: Arc::new(OnceLock::new()),
        }
    }

    pub(crate) fn recovery(instance: &str, host: &str, job: &str) -> Self {
        Self {
            job: Some(job.into()),
            ..Self::new(instance, host)
        }
    }

    pub(crate) fn times(&self) -> (UnixMillis, Option<UnixMillis>) {
        (self.started, self.completed.get().copied())
    }

    /// The containers of this runner and host that belong to job `id`, as of the round's read; none
    /// when the read failed (a container removed between the listing and the inspection fails it).
    pub(crate) fn containers_of(&self, id: &str, detailed: bool) -> Vec<Container> {
        detailed_mark(id, "round_wait_begin", detailed);
        let containers = self.containers(id, detailed);
        detailed_mark(id, "round_wait_end", detailed);
        containers
            .iter()
            .filter(|container| {
                let label = |key: &str| container.config.labels.get(key).map(String::as_str);
                label("wrq.runner") == Some(self.instance.as_str())
                    && label("wrq.host") == Some(self.host.as_str())
                    && label("wrq.job") == Some(id)
            })
            .cloned()
            .collect()
    }

    fn containers(&self, id: &str, detailed: bool) -> &[Container] {
        self.containers.get_or_init(|| {
            let read = || -> Result<Vec<Container>> {
                detailed_mark(id, "round_list_begin", detailed);
                let listed =
                    docker::Local.list_runner("container", &self.instance, self.job.as_deref());
                detailed_mark(id, "round_list_end", detailed);
                let ids = listed?;
                detailed_mark(id, "round_inspect_begin", detailed);
                let inspected = docker::inspect(&ids);
                detailed_mark(id, "round_inspect_end", detailed);
                inspected
            };
            let containers = read().unwrap_or_default();
            self.completed.get_or_init(now_unix);
            containers
        })
    }
}
