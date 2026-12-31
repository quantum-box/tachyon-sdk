//! `tachyon worker own`: this machine runs its owner's Coding Jobs.
//!
//! Unlike `tachyon worker run`, the worker belongs to the signed-in person.
//! Tachyon Cloud hands it only the jobs that person created for it. Each job
//! gets a fresh clone of the repository's default branch, Codex edits it in
//! a Docker container, and the host commits the result, pushes a new branch
//! and opens a draft pull request.
//!
//! The container is the boundary. It sees the clone, its own Codex home and
//! nothing else of the host, and it holds no GitHub credential. Everything
//! it leaves behind is untrusted: the host never runs git with the
//! container's `.git`, and takes only file contents from it.

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tachyon_sdk::apis::configuration::Configuration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

use crate::auth;
use crate::client::{http_error_status, ApiClient};
use crate::worker_cli::{default_worker_id, host_container_user, hostname, system_info};

const PROVIDER: &str = "containerized_codex";
const DEFAULT_IMAGE: &str = "ghcr.io/quantum-box/codex-runner:latest";
const LAUNCHD_LABEL: &str = "app.txcloud.tachyon.own-worker";
const GITHUB: &str = "https://github.com";
/// Events kept for the job's page. The API refuses more than 1 MiB.
const EVENT_LIMIT: usize = 300;
const EVENT_BYTES: usize = 256 * 1024;
const TEXT_BYTES: usize = 32 * 1024;
/// Shorter values of the Codex login are not secrets (`null`, a mode name).
const SECRET_MIN_LEN: usize = 20;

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
}

#[derive(Args, Clone)]
struct RunArgs {
    /// Repository jobs may work on, as owner/name. Repeat for more.
    #[arg(long = "repo", required = true, value_parser = parse_repository)]
    repositories: Vec<String>,

    /// Jobs to run at the same time.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u32).range(1..=16))]
    jobs: u32,

    /// Docker image with `codex` and the tools the repositories need.
    #[arg(long, default_value = DEFAULT_IMAGE)]
    image: String,

    /// Memory limit of one job.
    #[arg(long, default_value = "4g")]
    memory: String,

    /// CPU limit of one job.
    #[arg(long)]
    cpus: Option<String>,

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

pub async fn run(
    args: &OwnArgs,
    config: &Configuration,
    tenant_id: &str,
    profile: &str,
) -> Result<()> {
    match &args.command {
        OwnCommand::Uninstall => return uninstall().await,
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
        OwnCommand::Uninstall => unreachable!("handled above"),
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
                "metadata": { "repository": args.repository },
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
    parallel: usize,
    image: String,
    memory: String,
    cpus: Option<String>,
    timeout: Duration,
    container_user: String,
    /// Clones and job directories. Only this worker writes here.
    root: PathBuf,
    /// The person's own Codex sign-in.
    codex_login: PathBuf,
    git_base: String,
    /// Name and email of the commits.
    author: (String, String),
    docker: PathBuf,
    gh: PathBuf,
}

impl Settings {
    fn from_args(args: &RunArgs) -> Result<Self> {
        let home = dirs::home_dir().ok_or_else(|| anyhow!("home directory is not known"))?;
        let worker_id = own_worker_id(args.worker_id.as_deref());
        if !worker_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            bail!("worker id may contain only letters, digits, '-' and '_'");
        }
        let codex_home = env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));
        Ok(Self {
            root: home.join(".tachyon").join("own-worker").join(&worker_id),
            worker_id,
            repositories: args.repositories.clone(),
            parallel: args.jobs as usize,
            image: args.image.clone(),
            memory: args.memory.clone(),
            cpus: args.cpus.clone(),
            timeout: Duration::from_secs(args.timeout_minutes * 60),
            container_user: host_container_user()?,
            codex_login: codex_home.join("auth.json"),
            git_base: GITHUB.to_string(),
            author: (git_identity("user.name")?, git_identity("user.email")?),
            docker: "docker".into(),
            gh: "gh".into(),
        })
    }

    fn job_dir(&self, job_id: &str) -> PathBuf {
        self.root.join("jobs").join(job_id)
    }

    fn container(&self, job_id: &str) -> String {
        format!("tachyon-own-{}", job_id.to_lowercase())
    }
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
                    "system_info": system_info(),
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

    async fn heartbeat(&self, active: usize) -> Result<()> {
        let _: Value = self
            .api()
            .await?
            .post(
                &format!("/v1/agent/workers/{}/heartbeat", self.worker_id),
                &json!({
                    "active_jobs": active,
                    "status": if active == 0 { "idle" } else { "active" },
                }),
            )
            .await?;
        Ok(())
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

fn is_final(status: reqwest::StatusCode) -> bool {
    status.is_client_error()
        && !matches!(
            status,
            reqwest::StatusCode::UNAUTHORIZED
                | reqwest::StatusCode::REQUEST_TIMEOUT
                | reqwest::StatusCode::TOO_MANY_REQUESTS
        )
}

async fn serve(settings: Arc<Settings>, cloud: Arc<Cloud>) -> Result<()> {
    check_host(&settings).await?;
    cloud.register(&settings).await?;
    println!("Your worker is ready: {}", settings.worker_id);
    println!("repositories: {}", settings.repositories.join(", "));
    report_interrupted(&settings, &cloud).await;

    let repositories = Arc::new(Mutex::new(()));
    let mut running = JoinSet::new();
    let mut shutdown = Box::pin(crate::worker_cli::shutdown_signal());
    let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
    let mut poll = Duration::from_secs(3);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            Some(joined) = running.join_next(), if !running.is_empty() => {
                if let Err(error) = joined {
                    eprintln!("A job task stopped unexpectedly: {error}");
                }
            }
            _ = heartbeat.tick() => {
                if let Err(error) = cloud.heartbeat(running.len()).await {
                    eprintln!("Heartbeat failed: {error:#}");
                }
            }
            _ = tokio::time::sleep(poll), if running.len() < settings.parallel => {
                match cloud.claim().await {
                    Ok(Some(job)) => {
                        poll = Duration::from_secs(1);
                        println!("Started Coding Job {}", job.coding_job_id);
                        running.spawn(handle(
                            settings.clone(),
                            cloud.clone(),
                            repositories.clone(),
                            job,
                        ));
                    }
                    Ok(None) => poll = Duration::from_secs(3),
                    Err(error) => {
                        eprintln!("Could not ask for a job: {error:#}");
                        poll = Duration::from_secs(60);
                    }
                }
            }
        }
    }

    // Aborting drops the `docker run` clients; the containers are removed and
    // their jobs reported as stopped.
    running.shutdown().await;
    report_interrupted(&settings, &cloud).await;
    if let Err(error) = cloud.deregister().await {
        eprintln!("Could not deregister: {error:#}");
    }
    println!("Your worker stopped: {}", settings.worker_id);
    Ok(())
}

async fn check_host(settings: &Settings) -> Result<()> {
    if !settings.codex_login.is_file() {
        bail!(
            "{} is missing. Sign in with `codex login` and keep the login in a file \
             (`cli_auth_credentials_store = \"file\"` in ~/.codex/config.toml)",
            settings.codex_login.display()
        );
    }
    output(Command::new(&settings.docker).args(["version", "--format", "{{.Server.Version}}"]))
        .await
        .context("Docker is not running")?;
    output(Command::new(&settings.gh).args(["auth", "status", "--hostname", "github.com"]))
        .await
        .context("GitHub CLI is not signed in; run `gh auth login`")?;
    fs::create_dir_all(settings.root.join("jobs"))?;
    fs::create_dir_all(settings.root.join("repositories"))?;
    Ok(())
}

/// A job directory that outlives its task belongs to a worker that stopped.
async fn report_interrupted(settings: &Settings, cloud: &Cloud) {
    let Ok(entries) = fs::read_dir(settings.root.join("jobs")) else {
        return;
    };
    for entry in entries.flatten() {
        let job_id = entry.file_name().to_string_lossy().into_owned();
        remove_container(settings, &job_id).await;
        let report = failure(
            &settings.worker_id,
            "The worker on this machine stopped before the job ended",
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

async fn remove_container(settings: &Settings, job_id: &str) {
    let _ = Command::new(&settings.docker)
        .args(["rm", "-f", &settings.container(job_id)])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

async fn handle(
    settings: Arc<Settings>,
    cloud: Arc<Cloud>,
    repositories: Arc<Mutex<()>>,
    job: Job,
) {
    let job_id = job.coding_job_id.clone();
    // The ID names a directory and a branch.
    if job_id.is_empty() || !job_id.chars().all(|c| c.is_ascii_alphanumeric()) {
        eprintln!("Ignored a job with an unexpected ID");
        return;
    }
    let started_at = chrono::Utc::now().to_rfc3339();
    let work = tokio::time::timeout(settings.timeout, work(&settings, &repositories, &job));
    let result = tokio::select! {
        result = work => result.unwrap_or_else(|_| {
            Err(anyhow!("Stopped after {} minutes", settings.timeout.as_secs() / 60))
        }),
        _ = cancelled(&cloud, &job_id) => {
            remove_container(&settings, &job_id).await;
            remove_dir(&settings.job_dir(&job_id));
            println!("Cancelled Coding Job {job_id}");
            return;
        }
    };
    remove_container(&settings, &job_id).await;
    let mut report = match &result {
        Ok(done) => success(&settings.worker_id, done),
        Err(error) => failure(&settings.worker_id, &format!("{error:#}")),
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

fn failure(worker_id: &str, message: &str) -> Value {
    let message = clip(message, TEXT_BYTES);
    json!({
        "worker_id": worker_id,
        "status": "FAILED",
        "raw_events": [{ "event_type": "error", "payload": { "message": message } }],
        "error_message": message,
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

/// The repository a job may use. Container settings and environment come
/// from this machine's owner on this machine, never from the job.
fn admit<'a>(settings: &'a Settings, job: &Job) -> Result<&'a str> {
    if job.container_execution.is_some() || !job.environment.is_empty() {
        bail!("This worker takes no container settings or environment from a job");
    }
    if job.resume_session_id.is_some() {
        bail!("This worker starts each job afresh and cannot resume a session");
    }
    let requested = job
        .metadata
        .get("repository")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("The job names no repository"))?;
    settings
        .repositories
        .iter()
        .find(|allowed| allowed.eq_ignore_ascii_case(requested))
        .map(String::as_str)
        .ok_or_else(|| anyhow!("This worker is not allowed to work on {requested}"))
}

async fn work(settings: &Settings, repositories: &Mutex<()>, job: &Job) -> Result<Done> {
    let dir = settings.job_dir(&job.coding_job_id);
    fs::create_dir_all(&dir)?;
    let repository = admit(settings, job)?;
    let checkout = {
        let _one_fetch = repositories.lock().await;
        Checkout::prepare(settings, repository, &dir).await?
    };
    let turn = run_codex(settings, job, &checkout, &dir).await?;
    let secrets = login_secrets(&settings.codex_login)?;
    if contains_secret(turn.answer.as_bytes(), &secrets) {
        bail!("The answer contained the Codex sign-in, so nothing was published");
    }
    let mut done = Done {
        answer: turn.answer,
        session_id: turn.session_id,
        events: turn
            .events
            .into_iter()
            .filter(|event| !contains_secret(event.to_string().as_bytes(), &secrets))
            .collect(),
        branch: None,
        pr_url: None,
    };
    let title = job_title(job);
    if !checkout
        .commit(&title, &job.coding_job_id, &secrets, &settings.author)
        .await?
    {
        return Ok(done);
    }
    let branch = format!("tachyon/{}", job.coding_job_id.to_lowercase());
    checkout.push(&branch).await?;
    done.pr_url = Some(
        open_pull_request(
            settings,
            &checkout,
            &branch,
            &title,
            job,
            &done.answer,
            &dir,
        )
        .await?,
    );
    done.branch = Some(branch);
    Ok(done)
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

/// Every long string in the Codex login file.
fn login_secrets(login: &Path) -> Result<Vec<String>> {
    fn collect(value: &Value, into: &mut Vec<String>) {
        match value {
            Value::String(text) if text.len() >= SECRET_MIN_LEN => into.push(text.clone()),
            Value::Array(items) => items.iter().for_each(|item| collect(item, into)),
            Value::Object(fields) => fields.values().for_each(|item| collect(item, into)),
            _ => {}
        }
    }
    let content = fs::read(login).context("failed to read the Codex login")?;
    let mut secrets = Vec::new();
    collect(
        &serde_json::from_slice(&content).context("the Codex login is not JSON")?,
        &mut secrets,
    );
    Ok(secrets)
}

fn contains_secret(content: &[u8], secrets: &[String]) -> bool {
    secrets.iter().any(|secret| {
        content
            .windows(secret.len())
            .any(|window| window == secret.as_bytes())
    })
}

/// A job's copy of the default branch, twice: `work` is the container's,
/// with a `.git` it may do anything to; `git_dir` is the host's and never
/// enters the container.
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
                    // Hard links would let the container write into the cache.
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

    /// Git on the container's files with the host's own repository.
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

    /// Commits what the container changed. `false` when it changed nothing.
    async fn commit(
        &self,
        title: &str,
        job_id: &str,
        secrets: &[String],
        (name, email): &(String, String),
    ) -> Result<bool> {
        // `git add` would enter a submodule and read the container's config.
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
                bail!("{path} contained the Codex sign-in, so nothing was published ({id})");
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
    answer: &str,
    dir: &Path,
) -> Result<String> {
    // A mention in the model's text must not notify anyone.
    let answer = clip(answer, TEXT_BYTES).replace('@', "@\u{200b}");
    let body = dir.join("pull-request.md");
    fs::write(
        &body,
        format!(
            "{answer}\n\n---\nWritten by Codex on the requester's own machine \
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

fn docker_args(settings: &Settings, job_id: &str, work: &Path, codex_home: &Path) -> Vec<String> {
    let mut args: Vec<String> = [
        "run",
        "--rm",
        "--interactive",
        "--init",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--pids-limit=4096",
        "--network=bridge",
        "--workdir=/workspace",
        "--env=HOME=/tmp",
        "--env=CODEX_HOME=/codex-home",
        "--label=tachyon.worker.managed=true",
    ]
    .map(String::from)
    .to_vec();
    args.extend([
        format!("--name={}", settings.container(job_id)),
        format!("--user={}", settings.container_user),
        format!("--memory={}", settings.memory),
        format!("--volume={}:/workspace", work.display()),
        format!("--volume={}:/codex-home", codex_home.display()),
        // Codex renews the login in place; the rest of ~/.codex stays out.
        format!(
            "--volume={}:/codex-home/auth.json",
            settings.codex_login.display()
        ),
    ]);
    if let Some(cpus) = &settings.cpus {
        args.push(format!("--cpus={cpus}"));
    }
    args.push(settings.image.clone());
    // Docker is the sandbox: Codex's own needs capabilities dropped above.
    args.extend(
        [
            "codex",
            "exec",
            "--json",
            "--dangerously-bypass-approvals-and-sandbox",
            "-",
        ]
        .map(String::from),
    );
    args
}

#[derive(Debug, Default)]
struct Turn {
    answer: String,
    session_id: Option<String>,
    error: Option<String>,
    events: Vec<Value>,
    bytes: usize,
}

impl Turn {
    /// Takes one line of `codex exec --json`.
    fn read(&mut self, line: &str) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let text = |pointer: &str| {
            event
                .pointer(pointer)
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let kind = text("/type").unwrap_or_default();
        match kind.as_str() {
            "thread.started" => self.session_id = text("/thread_id"),
            "turn.failed" => self.error = text("/error/message"),
            "turn.completed" => self.error = None,
            "error" => self.error = text("/message"),
            "item.completed" if text("/item/type").as_deref() == Some("agent_message") => {
                self.answer = clip(&text("/item/text").unwrap_or_default(), TEXT_BYTES);
            }
            _ => {}
        }
        // A partial item is repeated in full when it completes.
        if matches!(kind.as_str(), "item.started" | "item.updated") || line.len() > EVENT_BYTES / 8
        {
            return;
        }
        self.events
            .push(json!({ "event_type": kind, "payload": event }));
        self.bytes += line.len();
        while self.events.len() > EVENT_LIMIT || self.bytes > EVENT_BYTES {
            let dropped = self.events.remove(0);
            self.bytes = self
                .bytes
                .saturating_sub(dropped["payload"].to_string().len());
        }
    }
}

async fn run_codex(
    settings: &Settings,
    job: &Job,
    checkout: &Checkout,
    dir: &Path,
) -> Result<Turn> {
    let codex_home = dir.join("codex-home");
    fs::create_dir_all(&codex_home)?;
    // The mount point must exist and belong to the container's user.
    fs::write(codex_home.join("auth.json"), "")?;
    let mut child = Command::new(&settings.docker)
        .args(docker_args(
            settings,
            &job.coding_job_id,
            &checkout.work,
            &codex_home,
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("failed to start Docker")?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let mut stderr = child.stderr.take().expect("stderr is piped");

    let write = async {
        // The container may exit before it reads everything.
        let _ = stdin.write_all(job.prompt.as_bytes()).await;
        drop(stdin);
    };
    let read = async {
        let mut turn = Turn::default();
        let mut line = Vec::new();
        loop {
            line.clear();
            if stdout.read_until(b'\n', &mut line).await? == 0 {
                return Ok::<_, std::io::Error>(turn);
            }
            turn.read(&String::from_utf8_lossy(&line));
        }
    };
    let complain = async {
        let mut tail = Vec::new();
        let mut chunk = [0_u8; 8192];
        while let Ok(read) = stderr.read(&mut chunk).await {
            if read == 0 {
                break;
            }
            tail.extend_from_slice(&chunk[..read]);
            let extra = tail.len().saturating_sub(4096);
            tail.drain(..extra);
        }
        String::from_utf8_lossy(&tail).trim().to_string()
    };
    let (_, turn, stderr) = tokio::join!(write, read, complain);
    let turn = turn.context("failed to read Codex")?;
    let status = child.wait().await?;
    if !status.success() || turn.error.is_some() {
        let secrets = login_secrets(&settings.codex_login)?;
        let reason = turn.error.unwrap_or(stderr);
        if contains_secret(reason.as_bytes(), &secrets) {
            bail!("Codex failed");
        }
        bail!("Codex failed: {reason}");
    }
    Ok(turn)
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
    // Fails when nothing is loaded yet.
    let _ = launchctl(&["bootout".as_ref(), service.as_ref()]).await;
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
    let _ = launchctl(&["bootout".as_ref(), service.as_ref()]).await;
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
        "--image",
        &args.image,
        "--memory",
        &args.memory,
    ]
    .map(String::from)
    .to_vec();
    arguments.extend(["--jobs".into(), args.jobs.to_string()]);
    arguments.extend(["--timeout-minutes".into(), args.timeout_minutes.to_string()]);
    arguments.extend([
        "--worker-id".into(),
        own_worker_id(args.worker_id.as_deref()),
    ]);
    if let Some(cpus) = &args.cpus {
        arguments.extend(["--cpus".into(), cpus.clone()]);
    }
    for repository in &args.repositories {
        arguments.extend(["--repo".into(), repository.clone()]);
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
