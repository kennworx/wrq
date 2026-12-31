//! Registers a repository runner and validates an idle identity before reuse.
//! Recheck the queued job before issuing the host a one-job offer.

use super::{agent, decode, registration, Gitea, LaunchPlan, Registration, SecretBytes};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct RegistrationToken {
    token: String,
}

#[derive(Serialize)]
struct RegisterRequest<'a> {
    name: &'a str,
    token: &'a str,
    labels: &'a [String],
    ephemeral: bool,
}

#[derive(Deserialize)]
struct RegisterResponse {
    runner: RegisteredRunner,
}

#[derive(Deserialize, Serialize)]
struct RegisteredRunner {
    // Connect encodes int64 as a decimal string. The daemon expects a number.
    #[serde(deserialize_with = "runner_id")]
    id: u64,
    #[serde(skip_deserializing)]
    address: String,
    uuid: String,
    name: String,
    token: String,
    labels: Vec<String>,
    // Connect's protobuf JSON omits the default false value.
    #[serde(default)]
    ephemeral: bool,
}

fn runner_id<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(serde::de::Error::custom)
}

#[derive(Deserialize)]
struct RepositoryRunner {
    #[serde(flatten)]
    registration: Registration,
    status: String,
    disabled: bool,
    #[serde(default)]
    runner_group_id: u64,
    labels: Vec<RunnerLabel>,
}

#[derive(Deserialize)]
struct RunnerLabel {
    name: String,
}

impl LaunchPlan {
    fn recheck(&self, gitea: &Gitea, agent: &ureq::Agent, token: &str) -> Result<()> {
        let (picked, _) = gitea.head(agent, token, self.job)?;
        anyhow::ensure!(
            picked.repository == self.repository
                && picked.waiting.run_id == self.run
                && picked.waiting.labels == self.labels,
            "Gitea launch candidate changed since admission"
        );
        Ok(())
    }

    pub(super) fn availability(
        &self,
        gitea: &Gitea,
        id: u64,
        name: &str,
    ) -> Result<registration::Availability> {
        use registration::Availability;
        let agent = agent();
        let token = gitea.token()?;
        // Unlike the admin endpoint this lookup only returns runners owned by the repository.
        let route = format!("/repos/{}/actions/runners", self.repository);
        let response = gitea.request(&agent, &token, "GET", &format!("{route}/{id}"))?;
        if response.status() == 404 {
            // A 404 can hide loss of access. Check the same scope before retiring credentials.
            #[derive(Deserialize)]
            struct Runners {
                runners: Vec<Registration>,
            }
            let page: Runners = gitea.get(&agent, &token, &format!("{route}?limit=1"))?;
            anyhow::ensure!(
                !page.runners.iter().any(|runner| runner.id == id),
                "inconsistent Gitea runner lookup"
            );
            return Ok(Availability::Retired);
        }
        let mut runner: RepositoryRunner = decode(response)?;
        let identity = runner.registration;
        anyhow::ensure!(identity.id == id && id > 0, "Gitea runner ID mismatch");
        anyhow::ensure!(
            matches!(runner.status.as_str(), "online" | "offline"),
            "unknown Gitea runner status"
        );
        if identity.name != name
            || identity.ephemeral
            || runner.disabled
            || runner.runner_group_id != 0
        {
            return Ok(Availability::Retired);
        }
        let mut expected: Vec<_> = self.labels.iter().collect();
        expected.sort_unstable();
        runner.labels.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        if !runner.labels.iter().map(|label| &label.name).eq(expected) {
            return Ok(Availability::Retired);
        }
        // Gitea derives busy from recent activity, so it can outlive a cleaned attempt.
        if identity.busy {
            return Ok(Availability::Busy);
        }
        self.recheck(gitea, &agent, &token)?;
        Ok(Availability::Ready)
    }

    pub(super) fn register(
        &self,
        gitea: &Gitea,
        name: &str,
        job_image: &str,
        ephemeral: bool,
    ) -> Result<(u64, SecretBytes)> {
        let address = gitea
            .api_url
            .strip_suffix("/api/v1")
            .context("invalid Gitea API base")?;
        let agent = agent();
        let token = gitea.token()?;
        self.recheck(gitea, &agent, &token)?;
        let registration: RegistrationToken = decode(gitea.request(
            &agent,
            &token,
            "POST",
            &format!(
                "/repos/{}/actions/runners/registration-token",
                self.repository
            ),
        )?)?;
        anyhow::ensure!(
            !registration.token.trim().is_empty() && registration.token != token,
            "invalid Gitea registration token"
        );
        // Register with bare labels like gitea-runner. Only its local file uses Docker mappings.
        let payload = serde_json::to_vec(&RegisterRequest {
            name,
            token: &registration.token,
            labels: &self.labels,
            ephemeral,
        })?;
        let response = super::super::response(
            agent
                .post(&format!(
                    "{address}/api/actions/runner.v1.RunnerService/Register"
                ))
                .set("Content-Type", "application/json")
                .set("Connect-Protocol-Version", "1")
                .send_bytes(&payload),
        )?;
        let RegisterResponse { mut runner } = decode(response)?;
        anyhow::ensure!(
            runner.id > 0
                && runner.ephemeral == ephemeral
                && runner.name == name
                && runner.labels == self.labels
                && !runner.uuid.trim().is_empty()
                && !runner.token.trim().is_empty()
                && runner.token != registration.token
                && runner.token != token,
            "invalid Gitea runner registration"
        );
        address.clone_into(&mut runner.address);
        for label in &mut runner.labels {
            label.push_str(":docker://");
            label.push_str(job_image);
        }
        Ok((runner.id, SecretBytes(serde_json::to_vec(&runner)?)))
    }
}
