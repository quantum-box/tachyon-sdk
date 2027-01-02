//! `tachyon worker own`: this machine runs its owner's Coding Jobs.
//!
//! Unlike `tachyon worker run`, the worker belongs to the signed-in person.
//! Tachyon Cloud hands it only the jobs that person created for it, on a
//! screen or through their Bot. Each job gets a fresh clone of the
//! repository's default branch, an agent edits it (pi, or Codex, Claude Code or
//! Antigravity when the job names one of their models), and the worker commits the
//! result, pushes a new branch and opens a draft pull request. A follow-up
//! continues the same conversation, clone, branch and pull request.
//!
//! [`sandbox`] is the boundary around the agent. Everything it leaves behind is
//! untrusted: the worker never runs git with the clone's own `.git`, and
//! takes only file contents from it.

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tachyon_sdk::apis::configuration::Configuration;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

use crate::auth;
use crate::client::{http_error_status, ApiClient};
use crate::worker_cli::{default_worker_id, hostname, system_info};

mod agents;
mod models;
mod sandbox;
mod sign_in;
mod subscriptions;
mod turn;

const PROVIDER: &str = "containerized_pi";
const LAUNCHD_LABEL: &str = "app.txcloud.tachyon.own-worker";
const GITHUB: &str = "https://github.com";
const TEXT_BYTES: usize = 32 * 1024;

#[derive(Args)]
pub struct OwnArgs {
    #[command(subcommand)]
    command: OwnCommand,
}

#[derive(Subcommand)]
enum OwnCommand {
    /// Take and run your jobs in the foreground until Ctrl-C
    Run(RunArgs),
    /// Keep running in the background from login (macOS)
    Install(RunArgs),
    /// Stop the background worker and remove it (macOS)
    Uninstall,
    /// Give this machine a job
    Ask(AskArgs),
    /// Let jobs use your Codex, Claude Code or Antigravity
    SignIn(agents::SignInArgs),
}

#[derive(Args, Clone)]
struct RunArgs {
    /// Repository jobs may work on, as owner/name. Repeat for more.
    #[arg(
        long = "repo",
        required_unless_present = "any_repository",
        value_parser = parse_repository
    )]
    repositories: Vec<String>,

    /// Let jobs work on every GitHub repository this machine can reach.
    #[arg(long = "any-repo")]
    any_repository: bool,

    /// Jobs to run at the same time.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u32).range(1..=16))]
    jobs: u32,

    /// Model provider of pi. Defaults to the one pi is set to.
    #[arg(long)]
    provider: Option<String>,

    /// Model of pi. Defaults to the one pi is set to.
    #[arg(long)]
    model: Option<String>,

    /// Another folder jobs may write to, such as a build cache. Repeat for
    /// more.
    #[arg(long = "allow-write")]
    writable: Vec<PathBuf>,

    /// Days after its last turn that work can be continued.
    #[arg(long, default_value_t = 7)]
    keep_days: u64,

    /// Stop a job after this many minutes.
    #[arg(long, default_value_t = 120)]
    timeout_minutes: u64,

    /// Stable worker ID. Defaults to own-<hostname>.
    #[arg(long)]
    worker_id: Option<String>,
}

#[derive(Args)]
struct AskArgs {
    /// Repository to work on, as owner/name.
    #[arg(long = "repo", value_parser = parse_repository)]
    repository: String,

    /// Worker ID when it is not the default of this machine.
    #[arg(long)]
    worker_id: Option<String>,

    /// What to do.
    prompt: String,
}

/// Stands for every repository in what the cloud is told. A cloud that does
/// not know it still goes by the names beside it.
const ANY_REPOSITORY: &str = "*";

fn parse_repository(value: &str) -> Result<String, String> {
    let valid = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    match value.split_once('/') {
        Some((owner, name)) if valid(owner) && valid(name) => Ok(value.to_ascii_lowercase()),
        _ => Err("expected owner/name".to_string()),
    }
}

fn own_worker_id(requested: Option<&str>) -> String {
    requested
        .map(str::to_string)
        .unwrap_or_else(|| default_worker_id().replacen("worker-", "own-", 1))
}

/// The folder of a worker, which its ID names.
fn worker_root(worker_id: &str) -> Result<PathBuf> {
    if !worker_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        bail!("worker id may contain only letters, digits, '-' and '_'");
    }
    let home = dirs::home_dir().ok_or_else(|| anyhow!("home directory is not known"))?;
    Ok(home.join(".tachyon").join("own-worker").join(worker_id))
}

pub async fn run(
    args: &OwnArgs,
    config: &Configuration,
    tenant_id: &str,
    profile: &str,
) -> Result<()> {
    match &args.command {
        OwnCommand::Uninstall => return uninstall().await,
        OwnCommand::SignIn(args) => return agents::sign_in(args).await,
        _ if tenant_id.is_empty() => {
            bail!("operator id is not configured. Run `tachyon login` or pass --tenant-id")
        }
        _ => {}
    }
    match &args.command {
        OwnCommand::Run(args) => {
            let settings = Settings::from_args(args)?;
            let cloud = Cloud::new(config, tenant_id, &settings.worker_id);
            serve(Arc::new(settings), Arc::new(cloud)).await
        }
        OwnCommand::Install(args) => install(args, tenant_id, profile).await,
        OwnCommand::Uninstall | OwnCommand::SignIn(_) => unreachable!("handled above"),
        OwnCommand::Ask(args) => ask(args, config, tenant_id).await,
    }
}

async fn ask(args: &AskArgs, config: &Configuration, tenant_id: &str) -> Result<()> {
    let worker_id = own_worker_id(args.worker_id.as_deref());
    let response: JobEnvelope = ApiClient::new(config, tenant_id)?
        .post_once(
            "/v1/agent/coding-jobs",
            &json!({
                "provider": PROVIDER,
                "prompt": args.prompt,
                "worker_id": worker_id,
                "use_worktree": true,
                "metadata": { "repository": args.repository, "execution_backend": "own_worker" },
            }),
        )
        .await
        .context("failed to create the Coding Job")?;
    println!("Coding Job: {}", response.job.coding_job_id);
    println!("worker_id: {worker_id}");
    Ok(())
}

#[derive(Debug, Clone)]
struct Settings {
    worker_id: String,
    repositories: Vec<String>,
    any_repository: bool,
    parallel: usize,
    /// For a job that names no model.
    model: models::PiModel,
    timeout: Duration,
    keep: Duration,
    /// Clones and job directories. Only this worker writes here.
    root: PathBuf,
    /// See [`sign_in::programs`].
    key_programs: Vec<String>,
    places: sandbox::Places,
    git_base: String,
    /// Name and email of the commits.
    author: (String, String),
    sandbox: PathBuf,
    pi: PathBuf,
    gh: PathBuf,
    codex: PathBuf,
    claude: PathBuf,
    /// The Antigravity CLI.
    agy: PathBuf,
}

impl Settings {
    /// The repositories jobs may work on, as the cloud and the log are told.
    fn agreed(&self) -> Vec<&str> {
        let any = self.any_repository.then_some(ANY_REPOSITORY);
        let named = self.repositories.iter().map(String::as_str);
        named.chain(any).collect()
    }

    fn from_args(args: &RunArgs) -> Result<Self> {
        let home = dirs::home_dir().ok_or_else(|| anyhow!("home directory is not known"))?;
        let worker_id = own_worker_id(args.worker_id.as_deref());
        let folder = |names: &[&str], default: &str| {
            names
                .iter()
                .find_map(env::var_os)
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(default))
        };
        let root = worker_root(&worker_id)?;
        let pi_home = if cfg!(target_os = "macos") {
            folder(&["PI_RS_HOME", "PI_CODING_AGENT_DIR"], ".pi-rs")
        } else {
            root.join("pi")
        };
        let mut private = vec![crate::auth::config_dir()?];
        private.extend(env::var_os("GH_CONFIG_DIR").map(PathBuf::from));
        if let Some(config) = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
            private.extend(["gh", "gcloud"].map(|name| config.join(name)));
        }
        private.retain(|path| path.is_absolute());
        let mut writable = Vec::new();
        for path in &args.writable {
            writable.push(
                path.canonicalize()
                    .with_context(|| format!("{} is not a folder", path.display()))?,
            );
        }
        Ok(Self {
            root,
            key_programs: sign_in::programs(&pi_home)?,
            worker_id,
            repositories: args.repositories.clone(),
            any_repository: args.any_repository,
            parallel: args.jobs as usize,
            model: models::PiModel {
                provider: args.provider.clone(),
                model: args.model.clone(),
            },
            timeout: Duration::from_secs(args.timeout_minutes * 60),
            keep: Duration::from_secs(args.keep_days * 24 * 60 * 60),
            places: sandbox::Places {
                cargo_home: folder(&["CARGO_HOME"], ".cargo"),
                pi_home,
                uses_pi: true,
                private,
                extra: writable,
                home,
            },
            git_base: GITHUB.to_string(),
            author: (git_identity("user.name")?, git_identity("user.email")?),
            sandbox: sandbox::PROGRAM.into(),
            pi: "pi".into(),
            gh: "gh".into(),
            codex: "codex".into(),
            claude: "claude".into(),
            agy: "agy".into(),
        })
    }

    fn job_dir(&self, job_id: &str) -> PathBuf {
        self.root.join("jobs").join(job_id)
    }

    fn workspace(&self, id: &str) -> Workspace {
        Workspace {
            dir: self.root.join("workspaces").join(id),
        }
    }
}

/// What the tasks of one worker share.
#[derive(Default)]
struct Shared {
    fetching: Mutex<()>,
    /// Workspaces a job works in now.
    busy: std::sync::Mutex<HashSet<String>>,
    /// How many jobs run each agent now.
    agents: std::sync::Mutex<HashMap<agents::Agent, usize>>,
}

struct Busy<'a>(&'a Shared, String);

impl Shared {
    fn enter(&self, workspace: &str) -> Result<Busy<'_>> {
        if !self.busy.lock().unwrap().insert(workspace.to_string()) {
            bail!("Another job is still working on this; ask again when it ends");
        }
        Ok(Busy(self, workspace.to_string()))
    }
}

struct UsesAgent<'a>(&'a Shared, agents::Agent);

impl Shared {
    /// The first job of an agent finds its home cleaned.
    fn start_agent(&self, settings: &Settings, agent: agents::Agent) -> Result<UsesAgent<'_>> {
        let mut running = self.agents.lock().unwrap();
        let count = running.entry(agent).or_default();
        if *count == 0 {
            agent.clean(settings)?;
        }
        *count += 1;
        Ok(UsesAgent(self, agent))
    }
}

impl Drop for UsesAgent<'_> {
    fn drop(&mut self) {
        if let Some(count) = self.0.agents.lock().unwrap().get_mut(&self.1) {
            *count -= 1;
        }
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.busy.lock().unwrap().remove(&self.1);
    }
}

/// One piece of work across its turns: the clone, the conversation, and
/// what was published.
struct Workspace {
    dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Published {
    repository: String,
    base: String,
    branch: Option<String>,
    pr_url: Option<String>,
}

impl Workspace {
    fn session(&self) -> PathBuf {
        self.dir.join("session").join("session.jsonl")
    }

    fn state(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    fn load(&self) -> Option<Published> {
        serde_json::from_slice(&fs::read(self.state()).ok()?).ok()
    }

    /// Also marks when the work was last used.
    fn save(&self, published: &Published) -> Result<()> {
        fs::write(self.state(), serde_json::to_vec(published)?).context("failed to record the work")
    }
}

/// The folder a job works in: its own, or that of the work it continues.
fn workspace_id(job: &Job) -> &str {
    job.metadata
        .get("own_workspace_id")
        .and_then(Value::as_str)
        .unwrap_or(&job.coding_job_id)
}

/// Names a directory, so nothing but what a ULID has.
fn is_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Asked at the start: without it a job would fail only after it ran.
fn git_identity(key: &str) -> Result<String> {
    let found = std::process::Command::new("git")
        .args(["config", "--global", "--includes", key])
        .output()
        .context("git is not installed")?;
    let value = String::from_utf8_lossy(&found.stdout).trim().to_string();
    if value.is_empty() {
        bail!("git {key} is not set; run `git config --global {key} \"...\"`");
    }
    Ok(value)
}

/// The API as the signed-in person. The access token expires while the
/// worker runs, so each call starts from the stored profile.
struct Cloud {
    config: Configuration,
    tenant_id: String,
    worker_id: String,
    refresh: Mutex<()>,
}

#[derive(Deserialize)]
struct JobEnvelope {
    job: Job,
}

#[derive(Deserialize)]
struct Claimed {
    job: Option<Job>,
}

#[derive(Debug, Clone, Deserialize)]
struct Job {
    coding_job_id: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    metadata: Value,
    #[serde(default)]
    environment: HashMap<String, String>,
    #[serde(default)]
    container_execution: Option<Value>,
    #[serde(default)]
    resume_session_id: Option<String>,
}

impl Cloud {
    fn new(config: &Configuration, tenant_id: &str, worker_id: &str) -> Self {
        Self {
            config: config.clone(),
            tenant_id: tenant_id.to_string(),
            worker_id: worker_id.to_string(),
            refresh: Mutex::new(()),
        }
    }

    async fn api(&self) -> Result<ApiClient> {
        let _one_refresh = self.refresh.lock().await;
        let mut config = self.config.clone();
        if let Some(context) = auth::runtime_auth_context() {
            if let Some(mut stored) = auth::load_profile(&context.profile)? {
                let expiring = stored
                    .expires_at
                    .is_some_and(|at| chrono::Utc::now().timestamp() + 60 >= at);
                if expiring {
                    stored = auth::refresh_access_token(
                        &context.oauth_config,
                        &context.profile,
                        &stored,
                    )
                    .await
                    .context("sign-in expired; run `tachyon login`")?;
                }
                if let Some(token) = auth::select_api_bearer_token(&stored) {
                    config.bearer_access_token = Some(token.value);
                }
            }
        }
        ApiClient::new(&config, &self.tenant_id)
    }

    async fn register(&self, settings: &Settings) -> Result<()> {
        let _: Value = self
            .api()
            .await?
            .post(
                "/v1/agent/workers/register",
                &json!({
                    "worker_id": self.worker_id,
                    "name": hostname().unwrap_or_else(|| self.worker_id.clone()),
                    "hostname": hostname(),
                    "capabilities": [PROVIDER],
                    "max_concurrent_jobs": settings.parallel,
                    "version": env!("CARGO_PKG_VERSION"),
                    "system_info": described(settings, models::offered(settings).await),
                    "own": true,
                }),
            )
            .await
            .context("failed to register this machine as your own worker")?;
        Ok(())
    }

    async fn claim(&self) -> Result<Option<Job>> {
        let claimed: Claimed = self
            .api()
            .await?
            .post_once(
                "/v1/agent/coding-jobs/claim",
                &json!({ "worker_id": self.worker_id, "provider": PROVIDER }),
            )
            .await?;
        Ok(claimed.job)
    }

    /// Returns whether the cloud wants to know what is left of this person's
    /// subscriptions.
    async fn heartbeat(
        &self,
        active: usize,
        subscriptions: Option<&[subscriptions::Balance]>,
    ) -> Result<bool> {
        let answer: Value = self
            .api()
            .await?
            .post(
                &format!("/v1/agent/workers/{}/heartbeat", self.worker_id),
                &json!({
                    "active_jobs": active,
                    "status": if active == 0 { "idle" } else { "active" },
                    "system_metrics": subscriptions.map(|read| json!({ "subscriptions": read })),
                }),
            )
            .await?;
        Ok(answer["report_subscriptions"] == true)
    }

    async fn deregister(&self) -> Result<()> {
        self.api()
            .await?
            .post_no_body(&format!("/v1/agent/workers/{}/deregister", self.worker_id))
            .await?;
        Ok(())
    }

    async fn is_cancelled(&self, job_id: &str) -> Result<bool> {
        let current: JobEnvelope = self
            .api()
            .await?
            .get(&format!("/v1/agent/coding-jobs/{job_id}"))
            .await?;
        Ok(current.job.status == "cancelled")
    }

    /// The result is the only record of the work, so it is retried.
    async fn complete(&self, job_id: &str, report: &Value) -> Result<()> {
        let path = format!("/v1/agent/coding-jobs/{job_id}/worker-complete");
        let mut wait = Duration::from_secs(2);
        for attempt in 1.. {
            let sent = async { self.api().await?.post::<_, Value>(&path, report).await }.await;
            match sent {
                Ok(_) => return Ok(()),
                Err(error) if attempt == 6 || http_error_status(&error).is_some_and(is_final) => {
                    return Err(error)
                }
                Err(_) => tokio::time::sleep(wait).await,
            }
            wait *= 2;
        }
        unreachable!("the loop returns")
    }
}

/// The repositories and the models tell the owner's Bot what it can ask this
/// machine for.
fn described(settings: &Settings, models: Vec<models::Choice>) -> Value {
    let mut info = json!(system_info());
    if !info.is_object() {
        info = json!({});
    }
    info["repositories"] = json!(settings.agreed());
    info["models"] = json!(models);
    info
}

fn is_final(status: reqwest::StatusCode) -> bool {
    status.is_client_error()
        && !matches!(
            status,
            reqwest::StatusCode::UNAUTHORIZED
                | reqwest::StatusCode::REQUEST_TIMEOUT
                | reqwest::StatusCode::TOO_MANY_REQUESTS
        )
}

/// When to ask for a job next. A point in time and not a wait: the loop
/// starts its waits over at every heartbeat, so a wait longer than the time
/// between two heartbeats would never end.
struct NextClaim(tokio::time::Instant);

impl NextClaim {
    fn after(wait: Duration) -> Self {
        Self(tokio::time::Instant::now() + wait)
    }

    async fn due(&self) {
        tokio::time::sleep_until(self.0).await;
    }
}

async fn serve(settings: Arc<Settings>, cloud: Arc<Cloud>) -> Result<()> {
    check_host(&settings).await?;
    let mut ready = models::Ready::now(&settings);
    cloud.register(&settings).await?;
    println!("Your worker is ready: {}", settings.worker_id);
    println!("repositories: {}", settings.agreed().join(", "));
    report_interrupted(&settings, &cloud).await;

    let shared = Arc::new(Shared::default());
    let mut running = JoinSet::new();
    let mut subscriptions = subscriptions::Watch::default();
    let mut shutdown = Box::pin(crate::worker_cli::shutdown_signal());
    let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
    let mut sweep = tokio::time::interval(Duration::from_secs(60 * 60));
    let mut claim = NextClaim::after(Duration::from_secs(3));
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            Some(joined) = running.join_next(), if !running.is_empty() => {
                if let Err(error) = joined {
                    eprintln!("A job task stopped unexpectedly: {error}");
                }
            }
            _ = heartbeat.tick() => {
                match cloud.heartbeat(running.len(), subscriptions.latest()).await {
                    Ok(wanted) => subscriptions.follow(wanted, &settings),
                    Err(error) => eprintln!("Heartbeat failed: {error:#}"),
                }
                // The owner signed in to one, removed it, or set pi to another model.
                let now = models::Ready::now(&settings);
                if now != ready {
                    match cloud.register(&settings).await {
                        Ok(()) => ready = now,
                        Err(error) => eprintln!("Could not tell what changed: {error:#}"),
                    }
                }
            }
            _ = sweep.tick() => forget_old_work(&settings, &shared),
            _ = claim.due(), if running.len() < settings.parallel => {
                match cloud.claim().await {
                    Ok(Some(job)) => {
                        claim = NextClaim::after(Duration::from_secs(1));
                        println!("Started Coding Job {}", job.coding_job_id);
                        running.spawn(handle(
                            settings.clone(),
                            cloud.clone(),
                            shared.clone(),
                            job,
                        ));
                    }
                    Ok(None) => claim = NextClaim::after(Duration::from_secs(3)),
                    Err(error) => {
                        eprintln!("Could not ask for a job: {error:#}");
                        claim = NextClaim::after(Duration::from_secs(60));
                    }
                }
            }
        }
    }

    // Aborting ends what the jobs run; they are reported as stopped.
    running.shutdown().await;
    report_interrupted(&settings, &cloud).await;
    if let Err(error) = cloud.deregister().await {
        eprintln!("Could not deregister: {error:#}");
    }
    println!("Your worker stopped: {}", settings.worker_id);
    Ok(())
}

async fn check_host(settings: &Settings) -> Result<()> {
    sandbox::check(&settings.sandbox)?;
    output(Command::new(&settings.pi).arg("--version"))
        .await
        .context("pi is not installed; it must be on PATH")?;
    output(Command::new(&settings.gh).args(["auth", "status", "--hostname", "github.com"]))
        .await
        .context("GitHub CLI is not signed in; run `gh auth login`")?;
    fs::create_dir_all(settings.root.join("jobs"))?;
    fs::create_dir_all(settings.root.join("repositories"))?;
    fs::create_dir_all(settings.root.join("workspaces"))?;
    Ok(())
}

/// A job directory that outlives its task belongs to a worker that stopped.
async fn report_interrupted(settings: &Settings, cloud: &Cloud) {
    let Ok(entries) = fs::read_dir(settings.root.join("jobs")) else {
        return;
    };
    for entry in entries.flatten() {
        let job_id = entry.file_name().to_string_lossy().into_owned();
        let session = fs::read_to_string(entry.path().join("workspace"))
            .ok()
            .filter(|id| is_id(id))
            .and_then(|id| turn::session_id(&settings.workspace(&id).session()));
        let report = failure(
            &settings.worker_id,
            "The worker on this machine stopped before the job ended",
            session,
        );
        match cloud.complete(&job_id, &report).await {
            // Kept for the next start: the cloud still shows it as running.
            Err(error) if !http_error_status(&error).is_some_and(is_final) => {
                eprintln!("Could not report stopped job {job_id}: {error:#}");
            }
            _ => remove_dir(&entry.path()),
        }
    }
}

fn remove_dir(path: &Path) {
    if let Err(error) = fs::remove_dir_all(path) {
        eprintln!("Could not remove {}: {error}", path.display());
    }
}

/// Removes the clones of work that nobody continued in time.
fn forget_old_work(settings: &Settings, shared: &Shared) {
    let Ok(entries) = fs::read_dir(settings.root.join("workspaces")) else {
        return;
    };
    for entry in entries.flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        // Entered, so that no job starts in it while it is removed.
        let Ok(_busy) = shared.enter(&id) else {
            continue;
        };
        let state = settings.workspace(&id).state();
        let used = fs::metadata(&state)
            .or_else(|_| entry.metadata())
            .and_then(|found| found.modified());
        if used.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > settings.keep)) {
            remove_dir(&entry.path());
        }
    }
}

async fn handle(settings: Arc<Settings>, cloud: Arc<Cloud>, shared: Arc<Shared>, job: Job) {
    let job_id = job.coding_job_id.clone();
    let workspace_id = workspace_id(&job).to_string();
    if !is_id(&job_id) || !is_id(&workspace_id) {
        eprintln!("Ignored a job with an unexpected ID");
        return;
    }
    let workspace = settings.workspace(&workspace_id);
    let started_at = chrono::Utc::now().to_rfc3339();
    let work = tokio::time::timeout(settings.timeout, work(&settings, &shared, &job));
    let result = tokio::select! {
        result = work => result.unwrap_or_else(|_| {
            Err(anyhow!("Stopped after {} minutes", settings.timeout.as_secs() / 60))
        }),
        _ = cancelled(&cloud, &job_id) => {
            remove_dir(&settings.job_dir(&job_id));
            if job.resume_session_id.is_none() && workspace.dir.exists() {
                remove_dir(&workspace.dir);
            }
            println!("Cancelled Coding Job {job_id}");
            return;
        }
    };
    let session = turn::session_id(&workspace.session());
    if result.is_err() && session.is_none() && workspace.dir.exists() {
        // Nothing to continue.
        remove_dir(&workspace.dir);
    }
    let mut report = match &result {
        Ok(done) => success(&settings.worker_id, done),
        Err(error) => failure(&settings.worker_id, &format!("{error:#}"), session),
    };
    report["started_at"] = json!(started_at);
    report["completed_at"] = json!(chrono::Utc::now().to_rfc3339());
    match cloud.complete(&job_id, &report).await {
        Ok(()) => {
            remove_dir(&settings.job_dir(&job_id));
            let outcome = match &result {
                Ok(Done {
                    pr_url: Some(url), ..
                }) => url.clone(),
                Ok(_) => "no file changed".to_string(),
                Err(error) => format!("failed: {error:#}"),
            };
            println!("Ended Coding Job {job_id}: {outcome}");
        }
        Err(error) => eprintln!("Could not report Coding Job {job_id}: {error:#}"),
    }
}

async fn cancelled(cloud: &Cloud, job_id: &str) {
    loop {
        tokio::time::sleep(Duration::from_secs(15)).await;
        if matches!(cloud.is_cancelled(job_id).await, Ok(true)) {
            return;
        }
    }
}

#[derive(Debug)]
struct Done {
    answer: String,
    session_id: Option<String>,
    events: Vec<Value>,
    branch: Option<String>,
    pr_url: Option<String>,
}

fn success(worker_id: &str, done: &Done) -> Value {
    json!({
        "worker_id": worker_id,
        "status": "SUCCEEDED",
        "result_json": { "output": done.answer, "branch": done.branch, "pr_url": done.pr_url },
        "raw_events": done.events,
        "exit_code": 0,
        "session_id": done.session_id,
        "worktree_used": true,
        "pr_url": done.pr_url,
    })
}

/// `session_id` lets the person continue from where the work stopped.
fn failure(worker_id: &str, message: &str, session_id: Option<String>) -> Value {
    let message = clip(message, TEXT_BYTES);
    json!({
        "worker_id": worker_id,
        "status": "FAILED",
        "raw_events": [{ "event_type": "error", "payload": { "message": message } }],
        "error_message": message,
        "session_id": session_id,
    })
}

fn clip(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// The repository a job may use. Settings and environment come
/// from this machine's owner on this machine, never from the job.
fn admit(settings: &Settings, job: &Job) -> Result<String> {
    if job.container_execution.is_some() || !job.environment.is_empty() {
        bail!("This worker takes no settings or environment from a job");
    }
    let requested = job
        .metadata
        .get("repository")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("The job names no repository"))?;
    // It becomes an address and a folder name, whoever wrote it.
    let repository =
        parse_repository(requested).map_err(|why| anyhow!("The job's repository: {why}"))?;
    if !settings.any_repository && !settings.repositories.contains(&repository) {
        bail!("This worker is not allowed to work on {repository}");
    }
    Ok(repository)
}

async fn work(settings: &Settings, shared: &Shared, job: &Job) -> Result<Done> {
    let dir = settings.job_dir(&job.coding_job_id);
    fs::create_dir_all(&dir)?;
    let repository = &admit(settings, job)?;
    let runner = models::for_job(settings, job)?;
    let id = workspace_id(job);
    let _busy = shared.enter(id)?;
    fs::write(dir.join("workspace"), id)?;
    let workspace = settings.workspace(id);
    let (checkout, mut published) = match &job.resume_session_id {
        Some(session) => resume(settings, &workspace, repository, session).await?,
        None => {
            let _one_fetch = shared.fetching.lock().await;
            let checkout = Checkout::prepare(settings, repository, &workspace.dir).await?;
            let published = Published {
                repository: repository.to_string(),
                base: checkout.base.clone(),
                branch: None,
                pr_url: None,
            };
            (checkout, published)
        }
    };
    workspace.save(&published)?;
    fs::create_dir_all(workspace.dir.join("session"))?;

    let _uses_agent = match &runner {
        models::Runner::Agent(agent, _) => Some(shared.start_agent(settings, *agent)?),
        models::Runner::Pi(_) => None,
    };
    let name = runner.name();
    // The agent may renew the sign-in while it works.
    let mut secrets = runner.secrets(settings)?;
    let key = match &runner {
        models::Runner::Pi(model) => {
            sign_in::model_key(
                &settings.places.pi_home,
                model.provider.as_deref(),
                &settings.key_programs,
            )
            .await?
        }
        models::Runner::Agent(..) => None,
    };
    secrets.extend(key.clone());
    let turn = turn::run(
        settings,
        &runner,
        &job.prompt,
        &checkout.work,
        &workspace.session(),
        key.as_deref(),
    )
    .await;
    secrets.extend(runner.secrets(settings)?);
    let mut turn = match turn {
        Err(error) if contains_secret(format!("{error:#}").as_bytes(), &secrets) => {
            bail!("{name} failed")
        }
        turn => turn?,
    };
    if contains_secret(turn.answer.as_bytes(), &secrets) {
        bail!("The answer contained {name}'s sign-in, so nothing was published");
    }
    let title = take_title(&mut turn.answer).unwrap_or_else(|| job_title(job));
    if checkout
        .commit(&title, &job.coding_job_id, name, &secrets, &settings.author)
        .await?
    {
        let branch = published
            .branch
            .clone()
            .unwrap_or_else(|| format!("tachyon/{}", id.to_lowercase()));
        checkout.push(&branch).await?;
        published.branch = Some(branch);
        // Recorded first: a follow-up can still open the pull request.
        workspace.save(&published)?;
    }
    if let (Some(branch), None) = (&published.branch, &published.pr_url) {
        published.pr_url = Some(
            open_pull_request(
                settings,
                &checkout,
                branch,
                &title,
                job,
                (name, &turn.answer),
                &dir,
            )
            .await?,
        );
        workspace.save(&published)?;
    }
    let mut answer = turn.answer;
    if let Some(url) = &published.pr_url {
        answer = format!("{answer}\n\nPR: {url}");
    }
    let events = turn
        .events
        .into_iter()
        .filter(|event| !contains_secret(event.to_string().as_bytes(), &secrets))
        .collect();
    Ok(Done {
        events: turn::closing(events, &answer),
        answer,
        session_id: turn::session_id(&workspace.session()),
        branch: published.branch,
        pr_url: published.pr_url,
    })
}

/// The clone and conversation of earlier work, if both are still as the
/// worker left them.
async fn resume(
    settings: &Settings,
    workspace: &Workspace,
    repository: &str,
    session: &str,
) -> Result<(Checkout, Published)> {
    let published = workspace
        .load()
        .filter(|_| turn::session_id(&workspace.session()).as_deref() == Some(session))
        .ok_or_else(|| {
            anyhow!(
                "This work is no longer on the machine (it is kept for {} days); start new work",
                settings.keep.as_secs() / 86_400
            )
        })?;
    if published.repository != repository {
        bail!("The work to continue is in {}", published.repository);
    }
    let checkout = Checkout {
        repository: repository.to_string(),
        url: format!("{}/{repository}.git", settings.git_base),
        base: published.base.clone(),
        work: workspace.dir.join("work"),
        git_dir: workspace.dir.join("host").join(".git"),
    };
    if let Some(url) = &published.pr_url {
        let state = output(
            Command::new(&settings.gh)
                .current_dir(&workspace.dir)
                .args(["pr", "view", url, "--json", "state", "--jq", ".state"]),
        )
        .await
        .context("could not check the pull request")?;
        if state.trim() != "OPEN" {
            bail!("{url} is no longer open; start new work");
        }
    }
    if let Some(branch) = &published.branch {
        let reference = format!("refs/heads/{branch}");
        let remote =
            output(with_github_login(&mut git()).args(["ls-remote", &checkout.url, &reference]))
                .await
                .context("could not check the branch")?;
        let ours = output(checkout.git().args(["rev-parse", "HEAD"])).await?;
        if remote.split_whitespace().next() != Some(ours.trim()) {
            bail!("{branch} was changed outside this machine; start new work");
        }
    }
    Ok((checkout, published))
}

/// Takes the title that pi ends its answer with off the answer.
fn take_title(answer: &mut String) -> Option<String> {
    let text = answer.trim_end();
    let (rest, last) = text.rsplit_once('\n')?;
    let title = last.trim().strip_prefix("Title:")?.trim().trim_matches('`');
    if title.is_empty() {
        return None;
    }
    let title = clip(title, 90);
    *answer = rest.trim_end().to_string();
    Some(title)
}

fn job_title(job: &Job) -> String {
    let text = job
        .metadata
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&job.prompt);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty());
    clip(line.unwrap_or("Coding Job"), 90)
}

fn contains_secret(content: &[u8], secrets: &[String]) -> bool {
    secrets.iter().any(|secret| {
        content
            .windows(secret.len())
            .any(|window| window == secret.as_bytes())
    })
}

/// A job's copy of the default branch, twice: `work` is pi's, with a
/// `.git` it may do anything to; `git_dir` is the worker's, which pi
/// cannot write.
struct Checkout {
    repository: String,
    url: String,
    base: String,
    work: PathBuf,
    git_dir: PathBuf,
}

/// Git with nothing inherited that could run a program the work tree names.
fn git() -> Command {
    let mut command = Command::new("git");
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command.env("GIT_TERMINAL_PROMPT", "0").args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "submodule.recurse=false",
        "-c",
        "diff.ignoreSubmodules=all",
        // Left behind by a fetch, it would replace the cache's files while
        // the cache is copied. Older Git reads only the second.
        "-c",
        "maintenance.autoDetach=false",
        "-c",
        "gc.autoDetach=false",
    ]);
    command
}

fn with_github_login(command: &mut Command) -> &mut Command {
    // The first, empty value drops the configured helpers.
    command.args([
        "-c",
        "credential.helper=",
        "-c",
        "credential.helper=!gh auth git-credential",
    ])
}

async fn output(command: &mut Command) -> Result<String> {
    let output = command
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("failed to start the command")?;
    if !output.status.success() {
        bail!(
            "{}",
            clip(String::from_utf8_lossy(&output.stderr).trim(), 4096)
        );
    }
    String::from_utf8(output.stdout).context("the command printed invalid UTF-8")
}

impl Checkout {
    async fn prepare(settings: &Settings, repository: &str, dir: &Path) -> Result<Self> {
        let url = format!("{}/{repository}.git", settings.git_base);
        let head =
            output(with_github_login(&mut git()).args(["ls-remote", "--symref", &url, "HEAD"]))
                .await
                .with_context(|| format!("failed to read {repository}"))?;
        let base = head
            .lines()
            .find_map(|line| line.strip_prefix("ref: refs/heads/")?.split('\t').next())
            .ok_or_else(|| anyhow!("{repository} has no default branch"))?
            .to_string();

        let cache = settings
            .root
            .join("repositories")
            .join(format!("{}.git", repository.replace('/', "__")));
        if !cache.join("HEAD").exists() {
            output(git().args(["init", "--quiet", "--bare"]).arg(&cache)).await?;
        }
        let reference = format!("refs/heads/{base}");
        output(
            with_github_login(&mut git())
                .arg("--git-dir")
                .arg(&cache)
                .args(["fetch", "--quiet", "--no-tags", &url])
                .arg(format!("+{reference}:{reference}")),
        )
        .await
        .with_context(|| format!("failed to fetch {repository}"))?;
        output(
            git()
                .arg("--git-dir")
                .arg(&cache)
                .args(["symbolic-ref", "HEAD", &reference]),
        )
        .await?;

        let work = dir.join("work");
        let host = dir.join("host");
        for (target, extra) in [(&work, None), (&host, Some("--no-checkout"))] {
            output(
                git()
                    // Hard links would let pi write into the cache.
                    .args(["clone", "--quiet", "--no-hardlinks", "--no-tags"])
                    .args(extra)
                    .arg(&cache)
                    .arg(target),
            )
            .await
            .context("failed to copy the repository")?;
        }
        let checkout = Self {
            repository: repository.to_string(),
            url,
            base,
            work,
            git_dir: host.join(".git"),
        };
        output(checkout.git().args(["read-tree", "HEAD"])).await?;
        output(git().arg("-C").arg(&checkout.work).args([
            "remote",
            "set-url",
            "origin",
            &checkout.url,
        ]))
        .await?;
        Ok(checkout)
    }

    /// Git on pi's files with the worker's own repository.
    fn git(&self) -> Command {
        let mut command = git();
        command
            .current_dir(&self.work)
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.work);
        command
    }

    /// Commits what pi changed. `false` when it changed nothing.
    async fn commit(
        &self,
        title: &str,
        job_id: &str,
        agent: &str,
        secrets: &[String],
        (name, email): &(String, String),
    ) -> Result<bool> {
        // `git add` would enter a submodule and read its config.
        let tree = output(self.git().args(["ls-tree", "-r", "-z", "HEAD"])).await?;
        for path in tree
            .split('\0')
            .filter_map(|entry| entry.strip_prefix("160000 ")?.split_once('\t'))
            .map(|(_, path)| path)
        {
            if fs::symlink_metadata(self.work.join(path).join(".git")).is_ok() {
                bail!("The job changed submodule {path}, which this worker does not publish");
            }
        }
        output(self.git().args(["add", "--all", "--", "."]))
            .await
            .context("failed to collect the changes")?;
        let changes = output(self.git().args([
            "diff",
            "--cached",
            "--raw",
            "--no-renames",
            "--no-ext-diff",
            // An added repository must show up here to be refused. The index
            // is compared, so git does not enter it.
            "--ignore-submodules=none",
            "-z",
            "HEAD",
        ]))
        .await?;
        let mut fields = changes.split('\0').filter(|field| !field.is_empty());
        let mut any = false;
        while let (Some(info), Some(path)) = (fields.next(), fields.next()) {
            any = true;
            // `:old-mode new-mode old-id new-id status`
            let mut parts = info.trim_start_matches(':').split(' ');
            let (mode, id) = (parts.nth(1).unwrap_or(""), parts.nth(1).unwrap_or(""));
            match mode {
                "000000" => continue,
                "160000" => bail!("The job added repository {path}, which cannot be published"),
                _ => {}
            }
            if contains_secret(path.as_bytes(), secrets)
                || contains_secret(&self.staged(path).await?, secrets)
            {
                bail!("{path} contained {agent}'s sign-in, so nothing was published ({id})");
            }
        }
        if !any {
            return Ok(false);
        }
        output(
            self.git()
                .arg("-c")
                .arg(format!("user.name={name}"))
                .arg("-c")
                .arg(format!("user.email={email}"))
                .args(["commit", "--quiet", "--no-verify", "-m", title, "-m"])
                .arg(format!("Tachyon-Coding-Job: {job_id}")),
        )
        .await
        .context("failed to commit")?;
        Ok(true)
    }

    async fn staged(&self, path: &str) -> Result<Vec<u8>> {
        let shown = self
            .git()
            .args(["cat-file", "blob"])
            .arg(format!(":0:{path}"))
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await?;
        if !shown.status.success() {
            bail!("failed to check {path} before publishing it");
        }
        Ok(shown.stdout)
    }

    async fn push(&self, branch: &str) -> Result<()> {
        output(
            with_github_login(&mut self.git())
                .args(["push", "--quiet", &self.url])
                .arg(format!("HEAD:refs/heads/{branch}")),
        )
        .await
        .context("failed to push the branch")?;
        Ok(())
    }
}

async fn open_pull_request(
    settings: &Settings,
    checkout: &Checkout,
    branch: &str,
    title: &str,
    job: &Job,
    (agent, answer): (&str, &str),
    dir: &Path,
) -> Result<String> {
    // A mention in the model's text must not notify anyone.
    let answer = clip(answer, TEXT_BYTES).replace('@', "@\u{200b}");
    let body = dir.join("pull-request.md");
    fs::write(
        &body,
        format!(
            "{answer}\n\n---\nWritten by {agent} on the requester's own machine \
             (Coding Job `{}`). Review it before merging.\n",
            job.coding_job_id
        ),
    )?;
    let printed = output(
        Command::new(&settings.gh)
            .current_dir(dir)
            .args(["pr", "create", "--draft", "--repo", &checkout.repository])
            .args(["--base", &checkout.base, "--head", branch, "--title", title])
            .arg("--body-file")
            .arg(&body),
    )
    .await
    .with_context(|| format!("pushed {branch} but could not open a pull request"))?;
    printed
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with("https://"))
        .map(str::to_string)
        .ok_or_else(|| anyhow!("gh did not print the pull request"))
}

fn launch_agent_path() -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .ok_or_else(|| anyhow!("home directory is not known"))?
        .join("Library/LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

fn require_macos() -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("Only macOS keeps your own worker in the background; use `tachyon worker own run`");
    }
    Ok(())
}

async fn launchctl(args: &[&OsStr]) -> Result<()> {
    output(Command::new("launchctl").args(args)).await?;
    Ok(())
}

/// Unloads the background worker and waits until launchd has let go of it.
/// `bootout` returns while the old process is still stopping, and a
/// `bootstrap` in that time fails and leaves no worker at all.
async fn unload(service: &str) -> Result<()> {
    // Fails when nothing is loaded.
    let _ = launchctl(&["bootout".as_ref(), service.as_ref()]).await;
    let gone = wait_until(Duration::from_secs(60), || async {
        launchctl(&["print".as_ref(), service.as_ref()])
            .await
            .is_err()
    })
    .await;
    if !gone {
        bail!("the background worker is still stopping; run this again in a minute");
    }
    Ok(())
}

/// Whether `ready` came true within `limit`.
async fn wait_until<F, R>(limit: Duration, mut ready: F) -> bool
where
    F: FnMut() -> R,
    R: std::future::Future<Output = bool>,
{
    let end = tokio::time::Instant::now() + limit;
    while !ready().await {
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    true
}

async fn launch_domain() -> Result<String> {
    let uid = output(Command::new("id").arg("-u")).await?;
    Ok(format!("gui/{}", uid.trim()))
}

async fn install(args: &RunArgs, tenant_id: &str, profile: &str) -> Result<()> {
    require_macos()?;
    check_host(&Settings::from_args(args)?).await?;
    let path = launch_agent_path()?;
    let log = dirs::home_dir()
        .ok_or_else(|| anyhow!("home directory is not known"))?
        .join("Library/Logs/tachyon-own-worker.log");
    let program = env::current_exe().context("failed to find the tachyon binary")?;
    let search = env::var("PATH").unwrap_or_default();
    fs::create_dir_all(path.parent().expect("the path has a parent"))?;
    fs::write(
        &path,
        launch_agent(
            &program,
            &run_arguments(args, tenant_id, profile),
            &search,
            &log,
        ),
    )?;
    let domain = launch_domain().await?;
    let service = format!("{domain}/{LAUNCHD_LABEL}");
    unload(&service).await?;
    launchctl(&["bootstrap".as_ref(), domain.as_ref(), path.as_ref()])
        .await
        .context("failed to start the background worker")?;
    println!("Your worker runs in the background from login.");
    println!("log: {}", log.display());
    println!("stop: tachyon worker own uninstall");
    Ok(())
}

async fn uninstall() -> Result<()> {
    require_macos()?;
    let service = format!("{}/{LAUNCHD_LABEL}", launch_domain().await?);
    unload(&service).await?;
    let path = launch_agent_path()?;
    if path.exists() {
        fs::remove_file(path)?;
    }
    println!("Your background worker is removed.");
    Ok(())
}

fn run_arguments(args: &RunArgs, tenant_id: &str, profile: &str) -> Vec<String> {
    let mut arguments: Vec<String> = [
        "--profile",
        profile,
        "--tenant-id",
        tenant_id,
        "worker",
        "own",
        "run",
    ]
    .map(String::from)
    .to_vec();
    arguments.extend(["--jobs".into(), args.jobs.to_string()]);
    arguments.extend(["--timeout-minutes".into(), args.timeout_minutes.to_string()]);
    arguments.extend([
        "--worker-id".into(),
        own_worker_id(args.worker_id.as_deref()),
    ]);
    arguments.extend(["--keep-days".into(), args.keep_days.to_string()]);
    for (name, value) in [("--provider", &args.provider), ("--model", &args.model)] {
        if let Some(value) = value {
            arguments.extend([name.to_string(), value.clone()]);
        }
    }
    for path in &args.writable {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.clone());
        arguments.extend(["--allow-write".into(), path.display().to_string()]);
    }
    for repository in &args.repositories {
        arguments.extend(["--repo".into(), repository.clone()]);
    }
    if args.any_repository {
        arguments.push("--any-repo".into());
    }
    arguments
}

fn launch_agent(program: &Path, arguments: &[String], search: &str, log: &Path) -> String {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let arguments: String = std::iter::once(program.display().to_string())
        .chain(arguments.iter().cloned())
        .map(|argument| format!("    <string>{}</string>\n", escape(&argument)))
        .collect();
    let log = escape(&log.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
{arguments}  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>{}</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>60</integer>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        escape(search)
    )
}

#[cfg(test)]
mod tests;
