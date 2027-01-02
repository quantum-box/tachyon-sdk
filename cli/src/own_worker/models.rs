//! The models a job may name.
//!
//! The worker tells Tachyon Cloud what it can use when it registers, the
//! best first. A job that names none runs on what the worker is set to.

use super::*;

/// What pi calls the sign-in with a ChatGPT plan.
const CHATGPT_PROVIDER: &str = "openai-chatgpt";
/// Offered when Codex does not say what the plan has.
const CHATGPT_MODEL: &str = "gpt-6.3-astra";
pub(super) const MAX_OFFERED: usize = 20;
pub(super) const TIMEOUT: Duration = Duration::from_secs(30);

/// A model, and whose sign-in pays for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Choice {
    pub(super) service: Service,
    pub(super) model: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Service {
    Chatgpt,
    /// What the worker, or else pi, is set to.
    Machine,
    /// Codex itself does the work, on a model of its sign-in.
    Codex,
    /// The same for Claude Code and for Antigravity.
    ClaudeCode,
    Antigravity,
}

/// What does the work of a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Runner {
    Pi(PiModel),
    /// With the name of its model.
    Agent(agents::Agent, String),
}

impl Runner {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Pi(_) => "pi",
            Self::Agent(agent, _) => agent.name(),
        }
    }

    pub(super) fn secrets(&self, settings: &Settings) -> Result<Vec<String>> {
        match self {
            Self::Pi(_) => sign_in::secrets(&settings.places.pi_home),
            Self::Agent(agent, _) => agent.secrets(settings),
        }
    }
}

/// What pi is told. What is missing it takes from its own settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PiModel {
    pub(super) provider: Option<String>,
    pub(super) model: Option<String>,
}

pub(super) fn is_model_name(name: &str) -> bool {
    !name.starts_with('-')
        && (1..=100).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The model of a job. One that this version does not know is refused, never
/// replaced by another.
pub(super) fn for_job(settings: &Settings, job: &Job) -> Result<Runner> {
    let asked = job
        .metadata
        .get("own_model")
        .filter(|asked| !asked.is_null());
    let Some(asked) = asked else {
        return Ok(Runner::Pi(settings.model.clone()));
    };
    let choice = Choice::deserialize(asked)
        .map_err(|_| anyhow!("This worker does not know the model the job asks for; update it"))?;
    let agent = |agent: agents::Agent| {
        if !is_model_name(&choice.model) {
            bail!("The job asks for a model with an invalid name");
        }
        if !agent.is_ready(settings) {
            bail!(
                "{} is not signed in for jobs on this machine; \
                 run `tachyon worker own sign-in` there",
                agent.name()
            );
        }
        Ok(Runner::Agent(agent, choice.model.clone()))
    };
    match choice.service {
        Service::Codex => agent(agents::Agent::Codex),
        Service::ClaudeCode => agent(agents::Agent::Claude),
        Service::Antigravity => agent(agents::Agent::Antigravity),
        // The setting may have changed since the job was asked for.
        Service::Machine if own_model(settings).as_deref() == Some(&choice.model) => {
            Ok(Runner::Pi(settings.model.clone()))
        }
        Service::Machine => bail!(
            "This machine is no longer set to the model the job asks for; \
             start new work to use the one it has now"
        ),
        Service::Chatgpt if is_model_name(&choice.model) => Ok(Runner::Pi(PiModel {
            provider: Some(CHATGPT_PROVIDER.to_string()),
            model: Some(choice.model),
        })),
        Service::Chatgpt => bail!("The job asks for a model with an invalid name"),
    }
}

/// The model the worker, or else pi, is set to.
fn own_model(settings: &Settings) -> Option<String> {
    let own = settings.model.model.clone();
    own.or_else(|| sign_in::default_model(&settings.places.pi_home))
}

/// What the choices of the owner follow from. It is read often, so it starts no
/// program.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Ready {
    chatgpt: bool,
    own_model: Option<String>,
    agents: Vec<agents::Agent>,
}

impl Ready {
    pub(super) fn now(settings: &Settings) -> Self {
        Self {
            chatgpt: sign_in::has(&settings.places.pi_home, CHATGPT_PROVIDER),
            own_model: own_model(settings),
            agents: agents::Agent::ALL
                .into_iter()
                .filter(|agent| agent.is_ready(settings))
                .collect(),
        }
    }
}

/// What the owner can choose from, the one to use by default first.
pub(super) async fn offered(settings: &Settings) -> Vec<Choice> {
    let pi_home = &settings.places.pi_home;
    let mut offered = Vec::new();
    if sign_in::has(pi_home, CHATGPT_PROVIDER) {
        let models = listed_by_codex(settings, false).await;
        offered.extend(models.into_iter().map(|model| Choice {
            service: Service::Chatgpt,
            model,
        }));
    }
    if let Some(model) = own_model(settings) {
        offered.push(Choice {
            service: Service::Machine,
            model,
        });
    }
    // Last, so that pi stays what a job runs on that names nothing.
    for (agent, service) in [
        (agents::Agent::Codex, Service::Codex),
        (agents::Agent::Claude, Service::ClaudeCode),
        (agents::Agent::Antigravity, Service::Antigravity),
    ] {
        if agent.is_ready(settings) {
            let models = agent.models(settings).await;
            offered.extend(models.into_iter().map(|model| Choice { service, model }));
        }
    }
    offered
}

/// The models of a ChatGPT plan, as Codex lists them: the one the owner uses,
/// or the one `for_jobs`.
pub(super) async fn listed_by_codex(settings: &Settings, for_jobs: bool) -> Vec<String> {
    let listed = tokio::time::timeout(TIMEOUT, ask_for_models(settings, for_jobs)).await;
    let mut models = match listed {
        Ok(Ok(models)) => models,
        // Codex's own words may name the account, so they are not logged.
        Ok(Err(_)) | Err(_) => vec![],
    };
    if models.is_empty() {
        models.push(CHATGPT_MODEL.to_string());
    }
    models.truncate(MAX_OFFERED);
    models
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    model: String,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    is_default: bool,
}

async fn ask_for_models(settings: &Settings, for_jobs: bool) -> Result<Vec<String>> {
    let mut answer =
        subscriptions::ask_codex(settings, for_jobs, "model/list", Some(json!({}))).await?;
    let mut listed: Vec<Listed> = serde_json::from_value(answer["data"].take())
        .context("codex answered in an unknown form")?;
    listed.retain(|found| !found.hidden && is_model_name(&found.model));
    // Keeps the order of the others.
    listed.sort_by_key(|found| !found.is_default);
    Ok(listed.into_iter().map(|found| found.model).collect())
}
