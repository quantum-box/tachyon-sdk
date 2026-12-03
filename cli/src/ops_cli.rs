use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use tachyon_sdk::apis::configuration::Configuration;

use crate::client::{print_json, truncate, ApiClient};
use crate::config::loader::{self, LoadedProjectConfig, ProjectConfig, RepositoryConfig};
use crate::resolve;

const SENTRY_EVENT_TAG_ALLOWLIST: [&str; 8] = [
    "event.name",
    "authz.money_path",
    "authz.action",
    "authz.principal_kind",
    "authz.principal_role",
    "authz.tenant_id",
    "authz.target_id",
    "authz.deny_reason",
];

#[derive(Debug, Clone, Args)]
pub struct OpsArgs {
    #[command(subcommand)]
    pub command: OpsCommand,
}

#[derive(Debug, Clone, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum OpsCommand {
    /// Manage deployment events
    Deployments {
        #[command(subcommand)]
        command: OpsDeploymentsCommand,
    },
    /// Manage scenario test reports
    Reports {
        #[command(subcommand)]
        command: ReportsCommand,
    },
    /// Manage coding-agent jobs
    CodingJobs {
        #[command(subcommand)]
        command: CodingJobsCommand,
    },
    /// Send chat notifications to configured Slack/Discord destinations
    #[command(visible_alias = "slack")]
    Notify {
        #[command(subcommand)]
        command: NotifyCommand,
    },
    /// Inspect and manage Sentry issues
    Sentry {
        #[command(subcommand)]
        command: SentryCommand,
    },
    /// Audited replay of delivered Field usage / accounting records
    /// (request, approve, execute, revoke, get). Host tenant only, human
    /// login session only.
    ErpReplays {
        #[command(subcommand)]
        command: crate::erp_replay_cli::ErpReplaysCommand,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum OpsDeploymentsCommand {
    /// List deployment events
    List {
        #[arg(long)]
        json: bool,
    },
    /// Get deployment event details
    Get {
        id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum ReportsCommand {
    /// List scenario test reports
    List {
        #[arg(long)]
        json: bool,
    },
    /// Get a scenario test report
    Get {
        run_id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum CodingJobsCommand {
    /// Run a managed Cloud Coding job.
    Run {
        /// Optional public HTTPS GitHub repository URL to clone.
        #[arg(long = "repo")]
        repository_url: Option<String>,
        /// Repository branch to clone.
        #[arg(long)]
        branch: Option<String>,
        /// Prompt to send. If omitted, stdin is read.
        #[arg(long)]
        prompt: Option<String>,
        /// Existing Cloud Coding job whose Codex thread and workspace should be resumed.
        #[arg(long)]
        resume_coding_job_id: Option<String>,
        /// Workload timeout in seconds (30-3600).
        #[arg(long)]
        timeout_seconds: Option<u32>,
        /// Codex sandbox mode (workspace-write or read-only).
        #[arg(long)]
        sandbox: Option<String>,
        /// Wait until the underlying coding job reaches a terminal status.
        #[arg(long)]
        wait: bool,
        /// Maximum wait time in seconds.
        #[arg(long, default_value_t = 1800)]
        wait_timeout_seconds: u64,
        /// Poll interval in seconds while waiting.
        #[arg(long, default_value_t = 5)]
        wait_interval_seconds: u64,
        /// Print the API response as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Create a coding job
    Create {
        /// Coding job provider (codex, claude_code, cursor_agent, opencode)
        #[arg(long)]
        provider: String,
        /// Prompt to send. If omitted, stdin is read.
        #[arg(long)]
        prompt: Option<String>,
        /// Context path to send. Can be specified multiple times.
        #[arg(long = "context-path")]
        context_paths: Vec<String>,
        /// Working directory recorded in metadata.cwd
        #[arg(long)]
        cwd: Option<String>,
        /// Repository name whose manifest repository.localPath is used as metadata.cwd
        #[arg(long)]
        repo: Option<String>,
        /// CloudApp manifest app name used to find its repository cwd
        #[arg(long = "cloud-app")]
        cloud_app: Option<String>,
        /// Environment variable to pass, formatted as KEY=VALUE.
        #[arg(long = "env")]
        environment: Vec<String>,
        /// Output profile name
        #[arg(long)]
        output_profile: Option<String>,
        /// Existing session ID to resume or group with this job.
        #[arg(long, visible_alias = "session-id")]
        resume_session_id: Option<String>,
        /// Owned Agent Session case ID (requires the verified-case-v1 API).
        #[arg(long)]
        agent_session_id: Option<String>,
        /// Target worker ID or name.
        #[arg(long)]
        worker_id: Option<String>,
        /// Use a git worktree for isolated editing.
        #[arg(long)]
        use_worktree: bool,
        /// Auto-merge the worktree branch on success.
        #[arg(long)]
        auto_merge: bool,
        /// Codex execution mode stored in metadata.codex_mode.
        #[arg(long)]
        codex_mode: Option<String>,
        /// Wait until the job reaches a terminal status.
        #[arg(long)]
        wait: bool,
        /// Maximum wait time in seconds.
        #[arg(long, default_value_t = 300)]
        wait_timeout_seconds: u64,
        /// Poll interval in seconds while waiting.
        #[arg(long, default_value_t = 2)]
        wait_interval_seconds: u64,
        /// Print the API response as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List coding jobs
    List {
        #[arg(long)]
        json: bool,
    },
    /// Get coding job details
    Get {
        coding_job_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Cancel a coding job
    Cancel { coding_job_id: String },
    /// List available coding job providers
    Providers {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum NotifyCommand {
    /// Send a plain-text notification
    Send {
        /// Notification text to send
        #[arg(long)]
        text: String,
        /// Slack user, Team, broadcast, or configured alias. Can be repeated.
        ///
        /// Team selectors accept a display name, @handle, User Group ID (S...),
        /// or raw Slack token (<!subteam^S...>). Names and handles use exact,
        /// case-insensitive matching; ambiguous or disabled Teams are rejected.
        #[arg(long = "mention", value_name = "MENTION")]
        mentions: Vec<String>,
        /// Stable thread key. Reuse the key of an earlier notification to reply in its
        /// Slack thread, or set a new key to make this notification repliable.
        #[arg(long = "thread-key")]
        thread_key: Option<String>,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
    /// Add an emoji reaction to a notification thread
    React {
        /// Thread key used when the notification was sent
        #[arg(long = "thread-key")]
        thread_key: String,
        /// Slack emoji name, with or without colons (e.g. eyes)
        #[arg(long)]
        emoji: String,
        /// Slack ts of the message to react to. Defaults to the notification message.
        #[arg(long)]
        ts: Option<String>,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
    /// List Slack users through the tenant's saved Slack connection
    Users {
        /// Deprecated and ignored; the server uses the tenant connection
        #[arg(long = "bot-token")]
        bot_token: Option<String>,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum SentryCommand {
    /// Inspect and manage Sentry issues
    #[command(visible_alias = "issue")]
    Issues {
        #[command(subcommand)]
        command: SentryIssuesCommand,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum SentryIssuesCommand {
    /// List Sentry issues
    List {
        /// Sentry project slug or id
        #[arg(long)]
        project: Option<String>,
        /// Sentry search query
        #[arg(long)]
        query: Option<String>,
        /// Maximum number of issues to return
        #[arg(long)]
        limit: Option<u32>,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
    /// Get Sentry issue details
    View {
        /// Numeric Sentry issue ID or short ID (for example TACHYON-API-1A2)
        issue_id: String,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
    /// Mark a Sentry issue as resolved
    Resolve {
        /// Numeric Sentry issue ID or short ID (for example TACHYON-API-1A2)
        issue_id: String,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
    /// Reopen a resolved or archived Sentry issue
    #[command(visible_alias = "reopen")]
    Unresolve {
        /// Numeric Sentry issue ID or short ID (for example TACHYON-API-1A2)
        issue_id: String,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
    /// Archive a Sentry issue until it is manually reopened
    #[command(visible_alias = "ignore")]
    Archive {
        /// Numeric Sentry issue ID or short ID (for example TACHYON-API-1A2)
        issue_id: String,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
    /// Assign a Sentry issue to a user
    Assign {
        /// Numeric Sentry issue ID or short ID (for example TACHYON-API-1A2)
        issue_id: String,
        /// Sentry user id, username, or email
        user: String,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
    /// Clear the assignee of a Sentry issue
    Unassign {
        /// Numeric Sentry issue ID or short ID (for example TACHYON-API-1A2)
        issue_id: String,
        /// Print the API response as JSON
        #[arg(long)]
        json: bool,
    },
}

// ---- Response types ----

#[derive(Debug, Deserialize, Serialize)]
struct OpsDeploymentResponse {
    id: String,
    operator_id: String,
    service_name: String,
    version: String,
    environment: String,
    status: String,
    ci_provider: Option<String>,
    ci_run_url: Option<String>,
    ci_repository: Option<String>,
    ci_branch: Option<String>,
    ci_commit_sha: Option<String>,
    error_message: Option<String>,
    started_at: String,
    completed_at: Option<String>,
    duration_ms: Option<i64>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct OpsDeploymentSummaryResponse {
    id: String,
    service_name: String,
    version: String,
    environment: String,
    status: String,
    ci_branch: Option<String>,
    ci_commit_sha: Option<String>,
    ci_run_url: Option<String>,
    started_at: String,
    completed_at: Option<String>,
    duration_ms: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct OpsDeploymentListResponse {
    deployments: Vec<OpsDeploymentSummaryResponse>,
    total: i64,
}

#[derive(Debug, Deserialize, Serialize)]
struct ScenarioReportResponse {
    id: String,
    status: String,
    total_scenarios: i32,
    passed_scenarios: i32,
    failed_scenarios: i32,
    total_duration_ms: i64,
    ci_repository: Option<String>,
    ci_branch: Option<String>,
    ci_commit_sha: Option<String>,
    ci_pull_request_number: Option<i64>,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct ScenarioReportListResponse {
    test_runs: Vec<ScenarioReportResponse>,
    total: i64,
}

#[derive(Debug, Deserialize, Serialize)]
struct CodingJobResponse {
    coding_job_id: String,
    provider: String,
    status: String,
    prompt: String,
    context_paths: Vec<String>,
    output_profile: Option<String>,
    environment: HashMap<String, String>,
    metadata: Value,
    container_execution: Option<Value>,
    executor: Value,
    normalized_output: Option<Value>,
    raw_events: Option<Vec<Value>>,
    artifacts: Option<Vec<Value>>,
    billing: Option<Value>,
    error_message: Option<String>,
    exit_code: Option<i32>,
    session_id: Option<String>,
    resume_session_id: Option<String>,
    use_worktree: bool,
    auto_merge: bool,
    assigned_worker_id: Option<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct CodingJobListResponse {
    jobs: Vec<CodingJobResponse>,
}

#[derive(Debug, Deserialize, Serialize)]
struct CodingJobCreatedResponse {
    job: CodingJobResponse,
}

#[derive(Debug, Deserialize)]
struct VerifiedCaseCreatedResponse {
    admission_contract: String,
    job: CodingJobResponse,
}

#[derive(Debug, Deserialize, Serialize)]
struct CodingJobProvidersResponse {
    providers: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct CloudCodingJobCreatedResponse {
    coding_job_id: String,
    job_run_id: String,
    worker_id: String,
    provider: String,
    execution_backend: String,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_pvc_claim: Option<String>,
}

#[derive(Debug, Serialize)]
struct CloudCodingJobCreateRequest {
    prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    repository_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume_coding_job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sandbox: Option<String>,
}

#[derive(Debug, Serialize)]
struct CodingJobCreateRequest {
    provider: String,
    prompt: String,
    context_paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_profile: Option<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    environment: HashMap<String, String>,
    metadata: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_session_id: Option<String>,
    use_worktree: bool,
    auto_merge: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct SendNotificationRequest {
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    mentions: Vec<String>,
    /// Stable key that threads the notification and lets replies be
    /// collected or answered later.
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_key: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SendNotificationResponse {
    accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_key: Option<String>,
}

#[derive(Debug, Serialize)]
struct AddReactionRequest {
    thread_key: String,
    emoji: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ts: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct AddReactionResponse {
    ok: bool,
    thread_key: String,
    channel_id: String,
    ts: String,
    emoji: String,
    #[serde(default)]
    already_reacted: bool,
}

#[derive(Debug, Deserialize, Serialize)]
struct ListSlackUsersResponse {
    users: Vec<SlackUser>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SlackUser {
    id: String,
    name: Option<String>,
    email: Option<String>,
    display_name: Option<String>,
    real_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct SlackUserGroup {
    id: String,
    name: String,
    handle: String,
    disabled: bool,
}

#[derive(Debug, Deserialize, Serialize)]
struct ListSlackUserGroupsResponse {
    user_groups: Vec<SlackUserGroup>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
enum SentryIssueListResponse {
    Wrapped {
        #[serde(default)]
        issues: Vec<SentryIssueResponse>,
    },
    Bare(Vec<SentryIssueResponse>),
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryIssueResponse {
    id: String,
    #[serde(default, alias = "shortId")]
    short_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    culprit: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    count: Option<Value>,
    #[serde(default, alias = "userCount")]
    user_count: Option<Value>,
    #[serde(default, alias = "firstSeen")]
    first_seen: Option<String>,
    #[serde(default, alias = "lastSeen")]
    last_seen: Option<String>,
    #[serde(default)]
    permalink: Option<String>,
    #[serde(default, alias = "assignedTo")]
    assigned_to: Option<SentryAssignedTo>,
    #[serde(default, alias = "latestEvent")]
    latest_event: Option<SentryEventResponse>,
    #[serde(
        default,
        alias = "latestEventDetails",
        skip_serializing_if = "Option::is_none"
    )]
    latest_event_details: Option<SentryEventDetails>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryAssignedTo {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    username: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryEventResponse {
    #[serde(default)]
    id: Option<String>,
    #[serde(default, alias = "eventID")]
    event_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default, alias = "dateCreated", alias = "date_created")]
    timestamp: Option<String>,
    #[serde(default)]
    level: Option<String>,
    #[serde(default, deserialize_with = "deserialize_sentry_event_tags")]
    tags: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryEventDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transaction: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exceptions: Vec<SentryExceptionDetails>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    breadcrumbs: Vec<SentryBreadcrumbDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<SentryRequestDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contexts: Option<SentryEventContexts>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryExceptionDetails {
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    exception_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mechanism: Option<SentryExceptionMechanism>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    frames: Vec<SentryStackFrame>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryExceptionMechanism {
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    mechanism_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handled: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryStackFrame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    function: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    column: Option<u64>,
    #[serde(
        default,
        rename = "in_app",
        alias = "inApp",
        skip_serializing_if = "Option::is_none"
    )]
    in_app: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryBreadcrumbDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r#type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryRequestDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryEventContexts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    browser: Option<SentryContextDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    os: Option<SentryContextDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device: Option<SentryContextDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<SentryContextDetails>,
}

#[derive(Debug, Deserialize, Serialize)]
struct SentryContextDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

fn deserialize_sentry_event_tags<'de, D>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let tags = BTreeMap::<String, String>::deserialize(deserializer)?;
    Ok(tags
        .into_iter()
        .filter(|(key, _)| SENTRY_EVENT_TAG_ALLOWLIST.contains(&key.as_str()))
        .collect())
}

#[derive(Debug, Serialize)]
struct SentryAssignRequest {
    user: String,
}

#[derive(Debug, Serialize)]
struct SentryStatusRequest {
    status: &'static str,
}

// ---- Handlers ----

async fn run_deployments_list(api: &ApiClient, json: bool) -> Result<()> {
    let response: OpsDeploymentListResponse = api.get("/v1/ops/deployments").await?;
    let OpsDeploymentListResponse {
        deployments: deps,
        total,
    } = response;
    if json {
        return print_json(&deps);
    }
    if deps.is_empty() {
        println!("No deployment events found.");
        return Ok(());
    }
    println!(
        "{:<28}  {:<20}  {:<12}  {:<12}  {:<16}  STARTED AT",
        "ID", "SERVICE", "ENVIRONMENT", "STATUS", "VERSION"
    );
    println!(
        "{:-<28}  {:-<20}  {:-<12}  {:-<12}  {:-<16}  {:-<19}",
        "", "", "", "", "", ""
    );
    for d in &deps {
        println!(
            "{:<28}  {:<20}  {:<12}  {:<12}  {:<16}  {}",
            d.id,
            truncate(&d.service_name, 20),
            d.environment,
            d.status,
            d.version,
            d.started_at,
        );
    }
    println!("Total: {total}");
    Ok(())
}

async fn run_deployments_get(api: &ApiClient, id: &str, json: bool) -> Result<()> {
    let d: OpsDeploymentResponse = api.get(&format!("/v1/ops/deployments/{id}")).await?;
    if json {
        return print_json(&d);
    }
    println!("ID:          {}", d.id);
    println!("Service:     {}", d.service_name);
    println!("Environment: {}", d.environment);
    println!("Status:      {}", d.status);
    println!("Version:     {}", d.version);
    println!("Created:     {}", d.created_at);
    Ok(())
}

async fn run_reports_list(api: &ApiClient, json: bool) -> Result<()> {
    let response: ScenarioReportListResponse = api.get("/v1/ops/scenario-reports").await?;
    let ScenarioReportListResponse {
        test_runs: reports,
        total,
    } = response;
    if json {
        return print_json(&reports);
    }
    if reports.is_empty() {
        println!("No scenario reports found.");
        return Ok(());
    }
    println!(
        "{:<28}  {:<10}  {:<8}  {:<8}  {:<8}  CREATED AT",
        "RUN ID", "STATUS", "TOTAL", "PASSED", "FAILED"
    );
    println!(
        "{:-<28}  {:-<10}  {:-<8}  {:-<8}  {:-<8}  {:-<19}",
        "", "", "", "", "", ""
    );
    for r in &reports {
        println!(
            "{:<28}  {:<10}  {:<8}  {:<8}  {:<8}  {}",
            r.id, r.status, r.total_scenarios, r.passed_scenarios, r.failed_scenarios, r.created_at,
        );
    }
    println!("Total: {total}");
    Ok(())
}

async fn run_reports_get(api: &ApiClient, run_id: &str, json: bool) -> Result<()> {
    let r: serde_json::Value = api
        .get(&format!("/v1/ops/scenario-reports/{run_id}"))
        .await?;
    if json {
        return print_json(&r);
    }
    println!("{}", serde_json::to_string_pretty(&r)?);
    Ok(())
}

fn read_prompt(prompt: &Option<String>) -> Result<String> {
    if let Some(prompt) = prompt {
        if prompt.trim().is_empty() {
            return Err(anyhow!("--prompt must not be empty"));
        }
        return Ok(prompt.clone());
    }

    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .context("read prompt from stdin")?;
    if buf.trim().is_empty() {
        return Err(anyhow!(
            "prompt is required. Pass --prompt or pipe prompt text to stdin"
        ));
    }
    Ok(buf)
}

fn parse_environment(values: &[String]) -> Result<HashMap<String, String>> {
    let mut environment = HashMap::new();
    for value in values {
        let Some((key, val)) = value.split_once('=') else {
            return Err(anyhow!(
                "--env must be formatted as KEY=VALUE, got '{value}'"
            ));
        };
        if key.is_empty() {
            return Err(anyhow!("--env key must not be empty"));
        }
        environment.insert(key.to_string(), val.to_string());
    }
    Ok(environment)
}

fn build_coding_job_metadata(
    provider: &str,
    cwd: Option<&str>,
    codex_mode: Option<&str>,
) -> Result<Value> {
    let cwd = match cwd {
        Some(cwd) => cwd.to_string(),
        None => std::env::current_dir()
            .context("resolve current directory")?
            .display()
            .to_string(),
    };
    let mut metadata = json!({
        "cwd": cwd,
        "source": "tachyon-cli",
    });

    if provider == "codex" || codex_mode.is_some() {
        metadata["codex_mode"] = json!(codex_mode.unwrap_or("app_server_ws"));
    }

    Ok(metadata)
}

fn resolve_manifest_path(manifest_path: &Path, value: &Path) -> PathBuf {
    if value.is_absolute() {
        value.to_path_buf()
    } else {
        manifest_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(value)
    }
}

#[derive(Debug)]
struct ManifestRepository<'a> {
    app_name: &'a str,
    repo_name: &'a str,
    local_path: &'a Path,
}

#[derive(Debug)]
struct ResolvedCodingJobCwd {
    cwd: String,
}

fn repository_entry<'a>(
    manifest_path: &Path,
    app_name: &'a str,
    repository: Option<&'a RepositoryConfig>,
) -> Result<ManifestRepository<'a>> {
    let repository = repository.ok_or_else(|| {
        anyhow!(
            "cloud app '{app_name}' in {} is missing repository",
            manifest_path.display()
        )
    })?;
    let repo_name = repository.name.as_deref().ok_or_else(|| {
        anyhow!(
            "cloud app '{app_name}' in {} is missing repository.name",
            manifest_path.display()
        )
    })?;
    let local_path = repository.local_path.as_deref().ok_or_else(|| {
        anyhow!(
            "repository '{repo_name}' for cloud app '{app_name}' in {} is missing repository.localPath",
            manifest_path.display()
        )
    })?;
    Ok(ManifestRepository {
        app_name,
        repo_name,
        local_path,
    })
}

fn collect_manifest_repositories<'a>(
    loaded: &'a LoadedProjectConfig,
) -> Result<Vec<ManifestRepository<'a>>> {
    let ProjectConfig {
        kind,
        metadata,
        spec,
        ..
    } = &loaded.config;
    match kind.as_deref().unwrap_or("CloudApp") {
        "CloudApp" => {
            let manifest_app_name = metadata
                .name
                .as_deref()
                .ok_or_else(|| anyhow!("CloudApp manifest is missing metadata.name"))?;
            Ok(vec![repository_entry(
                &loaded.path,
                manifest_app_name,
                spec.repository.as_ref(),
            )?])
        }
        "CloudApps" => spec
            .apps
            .iter()
            .map(|app| {
                let app_name = app.name.as_deref().ok_or_else(|| {
                    anyhow!(
                        "CloudApps entry in {} is missing name",
                        loaded.path.display()
                    )
                })?;
                repository_entry(&loaded.path, app_name, app.repository.as_ref())
            })
            .collect(),
        other => Err(anyhow!(
            "unsupported manifest kind '{other}' in {}",
            loaded.path.display()
        )),
    }
}

fn available_repos(repositories: &[ManifestRepository<'_>]) -> String {
    let mut names = repositories
        .iter()
        .map(|repository| repository.repo_name)
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    if names.is_empty() {
        "<none>".to_string()
    } else {
        names.join(", ")
    }
}

fn available_cloud_apps(repositories: &[ManifestRepository<'_>]) -> String {
    let mut names = repositories
        .iter()
        .map(|repository| repository.app_name)
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    if names.is_empty() {
        "<none>".to_string()
    } else {
        names.join(", ")
    }
}

fn resolve_repo_cwd_from_loaded(
    loaded: &LoadedProjectConfig,
    repo_name: &str,
) -> Result<ResolvedCodingJobCwd> {
    let repositories = collect_manifest_repositories(loaded)?;
    let matches = repositories
        .iter()
        .filter(|repository| repository.repo_name == repo_name)
        .collect::<Vec<_>>();
    match matches.len() {
        0 => Err(anyhow!(
            "unknown repo '{repo_name}' in {}. Available repos: {}",
            loaded.path.display(),
            available_repos(&repositories)
        )),
        1 => Ok(ResolvedCodingJobCwd {
            cwd: resolve_manifest_path(&loaded.path, matches[0].local_path)
                .display()
                .to_string(),
        }),
        _ => {
            let mut paths = matches
                .iter()
                .map(|repository| {
                    resolve_manifest_path(&loaded.path, repository.local_path)
                        .display()
                        .to_string()
                })
                .collect::<Vec<_>>();
            paths.sort();
            paths.dedup();
            if paths.len() == 1 {
                Ok(ResolvedCodingJobCwd {
                    cwd: paths[0].clone(),
                })
            } else {
                Err(anyhow!(
                    "multiple repositories named '{repo_name}' in {} have different local paths: {}",
                    loaded.path.display(),
                    paths.join(", ")
                ))
            }
        }
    }
}

fn resolve_cloud_app_cwd_from_loaded(
    loaded: &LoadedProjectConfig,
    app_name: &str,
) -> Result<ResolvedCodingJobCwd> {
    let repositories = collect_manifest_repositories(loaded)?;
    let matches = repositories
        .iter()
        .filter(|repository| repository.app_name == app_name)
        .collect::<Vec<_>>();
    match matches.len() {
        0 => Err(anyhow!(
            "unknown cloud app '{app_name}' in {}. Available cloud apps: {}",
            loaded.path.display(),
            available_cloud_apps(&repositories)
        )),
        1 => resolve_repo_cwd_from_loaded(loaded, matches[0].repo_name),
        _ => Err(anyhow!(
            "multiple cloud apps named '{app_name}' in {}",
            loaded.path.display()
        )),
    }
}

fn resolve_coding_job_cwd(
    config_flag: Option<&Path>,
    cwd: Option<&str>,
    repo: Option<&str>,
    cloud_app: Option<&str>,
) -> Result<Option<String>> {
    let specified = [cwd.is_some(), repo.is_some(), cloud_app.is_some()]
        .into_iter()
        .filter(|specified| *specified)
        .count();
    if specified > 1 {
        return Err(anyhow!(
            "--cwd, --repo, and --cloud-app are mutually exclusive"
        ));
    }

    if let Some(cwd) = cwd {
        return Ok(Some(cwd.to_string()));
    }

    match (repo, cloud_app) {
        (None, None) => Ok(None),
        (Some(repo), None) => {
            let loaded = loader::load_with_path(config_flag)?
                .ok_or_else(|| anyhow!("tachyon.yml not found. Run `tachyon init` first."))?;
            Ok(Some(resolve_repo_cwd_from_loaded(&loaded, repo)?.cwd))
        }
        (None, Some(cloud_app)) => {
            let loaded = loader::load_with_path(config_flag)?
                .ok_or_else(|| anyhow!("tachyon.yml not found. Run `tachyon init` first."))?;
            Ok(Some(
                resolve_cloud_app_cwd_from_loaded(&loaded, cloud_app)?.cwd,
            ))
        }
        (Some(_), Some(_)) => unreachable!("mutual exclusion checked above"),
    }
}

fn is_terminal_coding_job_status(status: &str) -> bool {
    matches!(status, "succeeded" | "failed" | "cancelled")
}

fn print_coding_job_created(job: &CodingJobResponse) {
    println!("Coding job created.");
    println!("Job ID:   {}", job.coding_job_id);
    println!("Provider: {}", job.provider);
    println!("Status:   {}", job.status);
    if let Some(worker_id) = &job.assigned_worker_id {
        println!("Worker:   {worker_id}");
    }
    if let Some(session_id) = &job.session_id {
        println!("Session:  {session_id}");
    } else if let Some(session_id) = &job.resume_session_id {
        println!("Session:  {session_id}");
    }
}

fn print_coding_job_final(job: &CodingJobResponse) -> Result<()> {
    println!("Final status: {}", job.status);
    if let Some(output) = &job.normalized_output {
        if let Some(text) = output.pointer("/body/text").and_then(Value::as_str) {
            println!("{text}");
        } else {
            println!("{}", serde_json::to_string_pretty(output)?);
        }
    }
    if let Some(error) = &job.error_message {
        println!("Error: {error}");
    }
    Ok(())
}

async fn wait_coding_job(
    api: &ApiClient,
    coding_job_id: &str,
    timeout_seconds: u64,
    interval_seconds: u64,
) -> Result<CodingJobResponse> {
    let started_at = Instant::now();
    let timeout = Duration::from_secs(timeout_seconds);
    let interval = Duration::from_secs(interval_seconds.max(1));

    loop {
        let response: CodingJobCreatedResponse = api
            .get(&format!("/v1/agent/coding-jobs/{coding_job_id}"))
            .await?;
        let job = response.job;
        if is_terminal_coding_job_status(&job.status) {
            return Ok(job);
        }
        if started_at.elapsed() >= timeout {
            return Err(anyhow!(
                "timed out waiting for coding job {coding_job_id} after {timeout_seconds}s"
            ));
        }
        tokio::time::sleep(interval).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_coding_jobs_run(
    api: &ApiClient,
    repository_url: Option<&str>,
    branch: Option<&str>,
    prompt: &Option<String>,
    resume_coding_job_id: Option<&str>,
    timeout_seconds: Option<u32>,
    sandbox: Option<&str>,
    wait: bool,
    wait_timeout_seconds: u64,
    wait_interval_seconds: u64,
    json: bool,
) -> Result<()> {
    let prompt = read_prompt(prompt)?;
    let request = CloudCodingJobCreateRequest {
        prompt,
        repository_url: repository_url.map(ToString::to_string),
        branch: branch.map(ToString::to_string),
        resume_coding_job_id: resume_coding_job_id.map(ToString::to_string),
        timeout_seconds,
        sandbox: sandbox.map(ToString::to_string),
    };

    let created: CloudCodingJobCreatedResponse =
        api.post("/v1/agent/cloud-coding-jobs", &request).await?;
    if !wait {
        if json {
            return print_json(&created);
        }
        println!("Coding job created.");
        println!("Coding job ID: {}", created.coding_job_id);
        println!("JobRun ID:   {}", created.job_run_id);
        println!("Status:      {}", created.status);
        return Ok(());
    }

    let final_job = wait_coding_job(
        api,
        &created.coding_job_id,
        wait_timeout_seconds,
        wait_interval_seconds,
    )
    .await?;
    if json {
        return print_json(&json!({
            "cloud_coding_job": created,
            "coding_job": final_job,
        }));
    }
    println!("Coding job created.");
    println!("Coding job ID: {}", created.coding_job_id);
    println!("JobRun ID:   {}", created.job_run_id);
    print_coding_job_final(&final_job)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_coding_jobs_create(
    api: &ApiClient,
    config_flag: Option<&Path>,
    provider: &str,
    prompt: &Option<String>,
    context_paths: &[String],
    cwd: Option<&str>,
    repo: Option<&str>,
    cloud_app: Option<&str>,
    environment: &[String],
    output_profile: Option<&str>,
    resume_session_id: Option<&str>,
    agent_session_id: Option<&str>,
    worker_id: Option<&str>,
    use_worktree: bool,
    auto_merge: bool,
    codex_mode: Option<&str>,
    wait: bool,
    wait_timeout_seconds: u64,
    wait_interval_seconds: u64,
    json: bool,
) -> Result<()> {
    if agent_session_id.is_some_and(|id| id.trim().is_empty()) {
        anyhow::bail!("--agent-session-id must not be empty");
    }
    let prompt = read_prompt(prompt)?;
    let cwd = resolve_coding_job_cwd(config_flag, cwd, repo, cloud_app)?;
    let context_paths = if context_paths.is_empty() {
        vec![".".to_string()]
    } else {
        context_paths.to_vec()
    };
    let worker_id = match worker_id {
        Some(worker_id) => Some(resolve::resolve_worker_id(api, worker_id).await?),
        None => None,
    };
    let request = CodingJobCreateRequest {
        provider: provider.to_string(),
        prompt,
        context_paths,
        output_profile: output_profile.map(ToString::to_string),
        environment: parse_environment(environment)?,
        metadata: build_coding_job_metadata(provider, cwd.as_deref(), codex_mode)?,
        resume_session_id: resume_session_id.map(ToString::to_string),
        agent_session_id: agent_session_id.map(ToString::to_string),
        use_worktree,
        auto_merge,
        worker_id,
    };

    let created: CodingJobCreatedResponse = if agent_session_id.is_some() {
        // This versioned route is an atomic capability boundary: old servers
        // must fail rather than ignore the case ID on the legacy route.
        let response: VerifiedCaseCreatedResponse = api
            .post_accepted_once_no_redirect("/v1/agent/coding-jobs/verified-case-v1", &request)
            .await
            .context("Case submission was not confirmed; check server state before retrying")?;
        if response.admission_contract != "verified-case-v1" {
            anyhow::bail!(
                "Server returned an unrecognized case admission contract; check server state before retrying"
            );
        }
        CodingJobCreatedResponse { job: response.job }
    } else {
        api.post("/v1/agent/coding-jobs", &request).await?
    };
    if !wait {
        if json {
            return print_json(&created);
        }
        print_coding_job_created(&created.job);
        return Ok(());
    }

    let final_job = wait_coding_job(
        api,
        &created.job.coding_job_id,
        wait_timeout_seconds,
        wait_interval_seconds,
    )
    .await?;
    let response = CodingJobCreatedResponse { job: final_job };
    if json {
        return print_json(&response);
    }
    print_coding_job_created(&created.job);
    print_coding_job_final(&response.job)
}

async fn run_coding_jobs_list(api: &ApiClient, json: bool) -> Result<()> {
    let response: CodingJobListResponse = api.get("/v1/agent/coding-jobs").await?;
    if json {
        return print_json(&response);
    }
    let jobs = response.jobs;
    if jobs.is_empty() {
        println!("No coding jobs found.");
        return Ok(());
    }
    println!(
        "{:<28}  {:<16}  {:<12}  CREATED AT",
        "JOB ID", "PROVIDER", "STATUS"
    );
    println!("{:-<28}  {:-<16}  {:-<12}  {:-<19}", "", "", "", "");
    for j in &jobs {
        println!(
            "{:<28}  {:<16}  {:<12}  {}",
            j.coding_job_id, j.provider, j.status, j.created_at,
        );
    }
    Ok(())
}

async fn run_coding_jobs_get(api: &ApiClient, coding_job_id: &str, json: bool) -> Result<()> {
    let j: CodingJobCreatedResponse = api
        .get(&format!("/v1/agent/coding-jobs/{coding_job_id}"))
        .await?;
    if json {
        return print_json(&j);
    }
    println!("{}", serde_json::to_string_pretty(&j)?);
    Ok(())
}

async fn run_coding_jobs_cancel(api: &ApiClient, coding_job_id: &str) -> Result<()> {
    api.post_no_body(&format!("/v1/agent/coding-jobs/{coding_job_id}/cancel"))
        .await?;
    println!("Coding job {coding_job_id} cancelled.");
    Ok(())
}

async fn run_coding_jobs_providers(api: &ApiClient, json: bool) -> Result<()> {
    let response: CodingJobProvidersResponse = api.get("/v1/agent/coding-jobs/providers").await?;
    if json {
        return print_json(&response);
    }
    let providers = response.providers;
    if providers.is_empty() {
        println!("No providers found.");
        return Ok(());
    }
    for provider in &providers {
        println!("{provider}");
    }
    Ok(())
}

async fn run_notify_send(
    api: &ApiClient,
    config_flag: Option<&Path>,
    text: &str,
    mentions: &[String],
    thread_key: Option<&str>,
    json: bool,
) -> Result<()> {
    let configured_aliases = configured_slack_mention_aliases(config_flag)?;
    let mentions = resolve_mentions(api, mentions, &configured_aliases).await?;
    let response: SendNotificationResponse = api
        .post(
            "/v1/chat/send",
            &SendNotificationRequest {
                text: text.to_string(),
                mentions,
                thread_key: thread_key.map(ToOwned::to_owned),
            },
        )
        .await?;
    if json {
        return print_json(&response);
    }
    if response.accepted {
        match response.thread_key.as_deref() {
            Some(key) => println!("Notification accepted (thread_key={key})."),
            None => println!("Notification accepted."),
        }
    } else {
        println!("Notification was not accepted.");
    }
    Ok(())
}

async fn run_notify_react(
    api: &ApiClient,
    thread_key: &str,
    emoji: &str,
    ts: Option<&str>,
    json: bool,
) -> Result<()> {
    let response: AddReactionResponse = api
        .post(
            "/v1/chat/reactions",
            &AddReactionRequest {
                thread_key: thread_key.to_string(),
                emoji: emoji.to_string(),
                ts: ts.map(ToOwned::to_owned),
            },
        )
        .await?;
    if json {
        return print_json(&response);
    }
    let state = if response.already_reacted {
        "already present"
    } else {
        "added"
    };
    println!(
        ":{}: {} on {} (ts {}).",
        response.emoji, state, response.channel_id, response.ts
    );
    Ok(())
}

async fn run_notify_users(api: &ApiClient, json: bool) -> Result<()> {
    let response: ListSlackUsersResponse = api.get("/v1/chat/users").await?;
    if json {
        return print_json(&response);
    }

    if response.users.is_empty() {
        println!("No Slack users found.");
        return Ok(());
    }

    println!("{:<14}  {:<36}  DISPLAY NAME", "USER ID", "EMAIL");
    println!("{:-<14}  {:-<36}  {:-<24}", "", "", "");
    for user in &response.users {
        println!(
            "{:<14}  {:<36}  {}",
            user.id,
            truncate(user.email.as_deref().unwrap_or("-"), 36),
            slack_user_display_name(user),
        );
    }
    Ok(())
}

async fn run_sentry_issues_list(
    api: &ApiClient,
    project: Option<&str>,
    query: Option<&str>,
    limit: Option<u32>,
    json: bool,
) -> Result<()> {
    let mut params = Vec::new();
    if let Some(project) = project.filter(|value| !value.trim().is_empty()) {
        params.push(("project", project));
    }
    if let Some(query) = query.filter(|value| !value.trim().is_empty()) {
        params.push(("query", query));
    }
    let limit_value;
    if let Some(limit) = limit {
        limit_value = limit.to_string();
        params.push(("limit", limit_value.as_str()));
    }

    let response: SentryIssueListResponse = api.get_query("/v1/ops/sentry/issues", &params).await?;
    if json {
        return print_json(&response);
    }
    let issues = sentry_issue_list_items(response);
    if issues.is_empty() {
        println!("No Sentry issues found.");
        return Ok(());
    }

    println!(
        "{:<14}  {:<12}  {:<10}  {:<10}  {:<8}  {:<18}  TITLE",
        "ISSUE", "ID", "PROJECT", "STATUS", "COUNT", "LAST SEEN"
    );
    println!(
        "{:-<14}  {:-<12}  {:-<10}  {:-<10}  {:-<8}  {:-<18}  {:-<60}",
        "", "", "", "", "", "", ""
    );
    for issue in &issues {
        println!(
            "{:<14}  {:<12}  {:<10}  {:<10}  {:<8}  {:<18}  {}",
            sentry_issue_label(issue),
            issue.id,
            truncate(issue.project.as_deref().unwrap_or("-"), 10),
            issue.status.as_deref().unwrap_or("-"),
            sentry_value_label(issue.count.as_ref()),
            issue.last_seen.as_deref().unwrap_or("-"),
            truncate(issue.title.as_deref().unwrap_or("-"), 60),
        );
    }
    Ok(())
}

async fn run_sentry_issue_view(api: &ApiClient, issue_id: &str, json: bool) -> Result<()> {
    let issue: SentryIssueResponse = api
        .get(&format!("/v1/ops/sentry/issues/{issue_id}"))
        .await?;
    if json {
        return print_json(&issue);
    }
    print_sentry_issue(&issue);
    Ok(())
}

async fn run_sentry_issue_resolve(api: &ApiClient, issue_id: &str, json: bool) -> Result<()> {
    let issue: SentryIssueResponse = api
        .post(
            &format!("/v1/ops/sentry/issues/{issue_id}/resolve"),
            &json!({}),
        )
        .await?;
    if json {
        return print_json(&issue);
    }
    println!("Sentry issue {} resolved.", sentry_issue_label(&issue));
    Ok(())
}

async fn run_sentry_issue_set_status(
    api: &ApiClient,
    issue_id: &str,
    status: &'static str,
    done_label: &str,
    json: bool,
) -> Result<()> {
    let issue: SentryIssueResponse = api
        .post(
            &format!("/v1/ops/sentry/issues/{issue_id}/status"),
            &SentryStatusRequest { status },
        )
        .await?;
    if json {
        return print_json(&issue);
    }
    println!("Sentry issue {} {done_label}.", sentry_issue_label(&issue));
    Ok(())
}

async fn run_sentry_issue_unassign(api: &ApiClient, issue_id: &str, json: bool) -> Result<()> {
    let issue: SentryIssueResponse = api
        .post(
            &format!("/v1/ops/sentry/issues/{issue_id}/unassign"),
            &json!({}),
        )
        .await?;
    if json {
        return print_json(&issue);
    }
    println!("Sentry issue {} unassigned.", sentry_issue_label(&issue));
    Ok(())
}

async fn run_sentry_issue_assign(
    api: &ApiClient,
    issue_id: &str,
    user: &str,
    json: bool,
) -> Result<()> {
    let request = SentryAssignRequest {
        user: user.to_string(),
    };
    let issue: SentryIssueResponse = api
        .post(
            &format!("/v1/ops/sentry/issues/{issue_id}/assign"),
            &request,
        )
        .await?;
    if json {
        return print_json(&issue);
    }
    println!(
        "Sentry issue {} assigned to {user}.",
        sentry_issue_label(&issue)
    );
    Ok(())
}

fn sentry_issue_label(issue: &SentryIssueResponse) -> &str {
    issue.short_id.as_deref().unwrap_or(&issue.id)
}

fn sentry_issue_list_items(response: SentryIssueListResponse) -> Vec<SentryIssueResponse> {
    match response {
        SentryIssueListResponse::Wrapped { issues } => issues,
        SentryIssueListResponse::Bare(issues) => issues,
    }
}

fn sentry_value_label(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(value) if value.is_null() => "-".to_string(),
        Some(value) => value.to_string(),
        None => "-".to_string(),
    }
}

fn sentry_assignee_label(assigned_to: Option<&SentryAssignedTo>) -> &str {
    assigned_to
        .and_then(|assignee| {
            assignee
                .name
                .as_deref()
                .filter(|value| !value.is_empty())
                .or_else(|| assignee.email.as_deref().filter(|value| !value.is_empty()))
                .or_else(|| {
                    assignee
                        .username
                        .as_deref()
                        .filter(|value| !value.is_empty())
                })
                .or_else(|| assignee.id.as_deref().filter(|value| !value.is_empty()))
        })
        .unwrap_or("-")
}

fn sentry_latest_event_label(latest_event: Option<&SentryEventResponse>) -> String {
    let Some(event) = latest_event else {
        return "-".to_string();
    };
    let id = event
        .event_id
        .as_deref()
        .or(event.id.as_deref())
        .unwrap_or("-");
    let title = event
        .title
        .as_deref()
        .or(event.message.as_deref())
        .unwrap_or("-");
    let timestamp = event.timestamp.as_deref().unwrap_or("-");
    format!("{id}  {timestamp}  {title}")
}

fn print_sentry_issue(issue: &SentryIssueResponse) {
    println!("Issue:        {}", sentry_issue_label(issue));
    println!("ID:           {}", issue.id);
    println!("Title:        {}", issue.title.as_deref().unwrap_or("-"));
    println!("Culprit:      {}", issue.culprit.as_deref().unwrap_or("-"));
    println!("Project:      {}", issue.project.as_deref().unwrap_or("-"));
    println!("Status:       {}", issue.status.as_deref().unwrap_or("-"));
    println!("Count:        {}", sentry_value_label(issue.count.as_ref()));
    println!(
        "Users:        {}",
        sentry_value_label(issue.user_count.as_ref())
    );
    println!(
        "Assigned To:  {}",
        sentry_assignee_label(issue.assigned_to.as_ref())
    );
    println!(
        "First Seen:   {}",
        issue.first_seen.as_deref().unwrap_or("-")
    );
    println!(
        "Last Seen:    {}",
        issue.last_seen.as_deref().unwrap_or("-")
    );
    println!(
        "Latest Event: {}",
        sentry_latest_event_label(issue.latest_event.as_ref())
    );
    println!(
        "Permalink:    {}",
        issue.permalink.as_deref().unwrap_or("-")
    );
    if let Some(details) = issue.latest_event_details.as_ref() {
        print_sentry_event_details(details);
    }
}

fn print_sentry_event_details(details: &SentryEventDetails) {
    println!("Latest Event Details:");
    for (label, value) in [
        ("Platform", details.platform.as_deref()),
        ("Environment", details.environment.as_deref()),
        ("Release", details.release.as_deref()),
        ("Transaction", details.transaction.as_deref()),
    ] {
        if let Some(value) = value {
            println!("  {label}: {value}");
        }
    }

    for (exception_index, exception) in details.exceptions.iter().enumerate() {
        println!(
            "  Exception {}: {}{}",
            exception_index + 1,
            exception.exception_type.as_deref().unwrap_or("Unknown"),
            exception
                .value
                .as_deref()
                .map(|value| format!(": {value}"))
                .unwrap_or_default()
        );
        if let Some(mechanism) = exception.mechanism.as_ref() {
            println!(
                "    Mechanism: {}{}",
                mechanism.mechanism_type.as_deref().unwrap_or("-"),
                mechanism
                    .handled
                    .map(|handled| format!(" (handled: {handled})"))
                    .unwrap_or_default()
            );
        }
        for (frame_index, frame) in exception.frames.iter().enumerate() {
            let location = match (frame.filename.as_deref(), frame.line, frame.column) {
                (Some(filename), Some(line), Some(column)) => {
                    format!("{filename}:{line}:{column}")
                }
                (Some(filename), Some(line), None) => format!("{filename}:{line}"),
                (Some(filename), None, _) => filename.to_string(),
                (None, Some(line), Some(column)) => format!("{line}:{column}"),
                (None, Some(line), None) => line.to_string(),
                (None, None, _) => "<unknown location>".to_string(),
            };
            let function = frame
                .function
                .as_deref()
                .or(frame.module.as_deref())
                .unwrap_or("<anonymous>");
            let in_app = if frame.in_app == Some(true) {
                " [in-app]"
            } else {
                ""
            };
            println!(
                "    Frame {:>2}: {function} at {location}{in_app}",
                frame_index + 1
            );
        }
    }

    if !details.breadcrumbs.is_empty() {
        println!("  Breadcrumbs:");
        for breadcrumb in &details.breadcrumbs {
            let timestamp = breadcrumb.timestamp.as_deref().unwrap_or("-");
            let category = breadcrumb.category.as_deref().unwrap_or("-");
            let level = breadcrumb.level.as_deref().unwrap_or("-");
            let breadcrumb_type = breadcrumb.r#type.as_deref().unwrap_or("-");
            let message = breadcrumb.message.as_deref().unwrap_or("");
            println!("    {timestamp}  {level}  {category} ({breadcrumb_type})  {message}");
        }
    }

    if let Some(request) = details.request.as_ref() {
        if request.method.is_some() || request.url.is_some() {
            println!(
                "  Request: {} {}",
                request.method.as_deref().unwrap_or("-"),
                request.url.as_deref().unwrap_or("-")
            );
        }
    }

    if let Some(contexts) = details.contexts.as_ref() {
        for (label, context) in [
            ("Browser", contexts.browser.as_ref()),
            ("OS", contexts.os.as_ref()),
            ("Device", contexts.device.as_ref()),
            ("Runtime", contexts.runtime.as_ref()),
        ] {
            if let Some(context) = context {
                let description = [
                    context.name.as_deref(),
                    context.version.as_deref(),
                    context.family.as_deref(),
                    context.brand.as_deref(),
                    context.model.as_deref(),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
                if !description.is_empty() {
                    println!("  {label}: {description}");
                }
            }
        }
    }
}

fn normalize_mentions(mentions: &[String]) -> Result<Vec<String>> {
    let parsed = mentions
        .iter()
        .map(|mention| parse_mention(mention))
        .collect::<Result<Vec<_>>>()?;
    Ok(dedupe_parsed_mentions(parsed))
}

fn dedupe_parsed_mentions(mentions: Vec<ParsedMention>) -> Vec<String> {
    let mut resolved = Vec::with_capacity(mentions.len());
    let mut seen = HashSet::new();

    for mention in mentions {
        let mention = mention.normalized;
        if seen.insert(mention.clone()) {
            resolved.push(mention);
        }
    }

    resolved
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MentionInputKind {
    Broadcast,
    UserId,
    UserGroupId,
    Handle,
    NameOrAlias,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedMention {
    kind: MentionInputKind,
    normalized: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConfiguredMentionAliasTarget {
    UserGroup(String),
    Other,
}

type ConfiguredMentionAliases = HashMap<String, ConfiguredMentionAliasTarget>;

fn parse_mention(input: &str) -> Result<ParsedMention> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("Slack mention cannot be empty");
    }
    if trimmed.chars().any(char::is_control) {
        bail!("Slack mention contains control characters");
    }

    if let Some(token) = normalize_broadcast_mention(trimmed)? {
        return Ok(ParsedMention {
            kind: MentionInputKind::Broadcast,
            normalized: token,
        });
    }
    if let Some(token) = normalize_user_mention(trimmed)? {
        return Ok(ParsedMention {
            kind: MentionInputKind::UserId,
            normalized: token,
        });
    }
    if let Some(token) = normalize_user_group_mention(trimmed)? {
        return Ok(ParsedMention {
            kind: MentionInputKind::UserGroupId,
            normalized: token,
        });
    }
    if trimmed.starts_with('<') || trimmed.ends_with('>') {
        bail!("Malformed Slack mention: {trimmed}");
    }

    let kind = if is_mention_handle(trimmed) {
        MentionInputKind::Handle
    } else {
        MentionInputKind::NameOrAlias
    };
    Ok(ParsedMention {
        kind,
        normalized: trimmed.to_string(),
    })
}

fn is_mention_handle(input: &str) -> bool {
    input
        .strip_prefix('@')
        .is_some_and(|handle| !handle.is_empty() && !handle.chars().any(char::is_whitespace))
}

fn configured_slack_mention_aliases(
    config_flag: Option<&Path>,
) -> Result<ConfiguredMentionAliases> {
    let aliases = loader::load(config_flag)?
        .and_then(|config| config.spec.chat)
        .and_then(|chat| chat.slack)
        .map(|slack| {
            slack
                .mention_aliases
                .into_iter()
                .filter(|entry| !entry.alias.is_empty())
                .map(|entry| {
                    let target = match (entry.kind.as_deref(), entry.group_id) {
                        (Some("user_group"), Some(group_id)) => {
                            ConfiguredMentionAliasTarget::UserGroup(group_id)
                        }
                        _ => ConfiguredMentionAliasTarget::Other,
                    };
                    (entry.alias, target)
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(aliases)
}

fn is_email_mention(input: &str) -> bool {
    let Some((local, domain)) = input.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !input.chars().any(char::is_whitespace)
        && !domain.contains('@')
}

fn needs_user_group_directory(
    mention: &ParsedMention,
    configured_aliases: &ConfiguredMentionAliases,
) -> bool {
    if let Some(target) = configured_aliases.get(&mention.normalized) {
        return matches!(target, ConfiguredMentionAliasTarget::UserGroup(_));
    }

    match mention.kind {
        MentionInputKind::UserGroupId | MentionInputKind::Handle => true,
        MentionInputKind::NameOrAlias => !is_email_mention(&mention.normalized),
        MentionInputKind::Broadcast | MentionInputKind::UserId => false,
    }
}

async fn resolve_mentions(
    api: &ApiClient,
    mentions: &[String],
    configured_aliases: &ConfiguredMentionAliases,
) -> Result<Vec<String>> {
    let parsed = mentions
        .iter()
        .map(|mention| parse_mention(mention))
        .collect::<Result<Vec<_>>>()?;
    if !parsed
        .iter()
        .any(|mention| needs_user_group_directory(mention, configured_aliases))
    {
        return normalize_mentions(mentions);
    }

    let response: ListSlackUserGroupsResponse = api.get("/v1/chat/user-groups").await?;
    resolve_mentions_with_user_groups(parsed, &response.user_groups, configured_aliases)
}

fn resolve_mentions_with_user_groups(
    mentions: Vec<ParsedMention>,
    user_groups: &[SlackUserGroup],
    configured_aliases: &ConfiguredMentionAliases,
) -> Result<Vec<String>> {
    let mut resolved = Vec::with_capacity(mentions.len());
    let mut seen = HashSet::new();

    for mention in mentions {
        let value = if let Some(target) = configured_aliases.get(&mention.normalized) {
            if let ConfiguredMentionAliasTarget::UserGroup(group_id) = target {
                let matches = user_groups
                    .iter()
                    .filter(|group| group.id == *group_id)
                    .collect::<Vec<_>>();
                resolve_required_user_group(
                    "ProjectConfig alias",
                    &format!("{} -> {group_id}", mention.normalized),
                    matches,
                )?;
            }
            mention.normalized
        } else {
            match mention.kind {
                MentionInputKind::UserGroupId => {
                    let group_id = normalized_user_group_id(&mention.normalized)
                        .expect("normalized Slack User Group mention contains an ID");
                    let matches = user_groups
                        .iter()
                        .filter(|group| group.id == group_id)
                        .collect::<Vec<_>>();
                    resolve_required_user_group("User Group ID", group_id, matches)?
                }
                MentionInputKind::Handle => {
                    let handle = mention.normalized.trim_start_matches('@');
                    let matches = user_groups
                        .iter()
                        .filter(|group| normalized_eq(&group.handle, handle))
                        .collect::<Vec<_>>();
                    resolve_required_user_group("handle", &mention.normalized, matches)?
                }
                MentionInputKind::NameOrAlias if !is_email_mention(&mention.normalized) => {
                    let matches = user_groups
                        .iter()
                        .filter(|group| normalized_eq(&group.name, &mention.normalized))
                        .collect::<Vec<_>>();
                    if matches.is_empty() {
                        mention.normalized
                    } else {
                        resolve_required_user_group("name", &mention.normalized, matches)?
                    }
                }
                MentionInputKind::Broadcast
                | MentionInputKind::UserId
                | MentionInputKind::NameOrAlias => mention.normalized,
            }
        };

        if seen.insert(value.clone()) {
            resolved.push(value);
        }
    }

    Ok(resolved)
}

fn normalized_user_group_id(mention: &str) -> Option<&str> {
    mention
        .strip_prefix("<!subteam^")
        .and_then(|value| value.strip_suffix('>'))
}

fn normalized_eq(left: &str, right: &str) -> bool {
    left.trim().to_lowercase() == right.trim().to_lowercase()
}

fn resolve_required_user_group(
    selector_kind: &str,
    selector: &str,
    mut matches: Vec<&SlackUserGroup>,
) -> Result<String> {
    matches.sort_by(|left, right| left.id.cmp(&right.id));

    match matches.as_slice() {
        [] => bail!(
            "Slack Team {selector_kind} '{selector}' was not found; notification was not sent"
        ),
        [group] if group.disabled => bail!(
            "Slack Team '{}' (@{}, {}) is disabled; notification was not sent",
            group.name,
            group.handle,
            group.id
        ),
        [group] => normalize_user_group_mention(&group.id)?.ok_or_else(|| {
            anyhow!(
                "Slack User Group API returned an invalid group ID: {}",
                group.id
            )
        }),
        groups => {
            let candidates = groups
                .iter()
                .map(|group| {
                    format!(
                        "{} (@{}, {}, {})",
                        group.name,
                        group.handle,
                        group.id,
                        if group.disabled { "disabled" } else { "active" }
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "Slack Team {selector_kind} '{selector}' is ambiguous; candidates: {candidates}; use @handle or a User Group ID"
            )
        }
    }
}

fn normalize_broadcast_mention(input: &str) -> Result<Option<String>> {
    match input.to_ascii_lowercase().as_str() {
        "here" | "@here" | "<!here>" => Ok(Some("<!here>".to_string())),
        "channel" | "@channel" | "<!channel>" => Ok(Some("<!channel>".to_string())),
        _ => Ok(None),
    }
}

fn normalize_user_mention(input: &str) -> Result<Option<String>> {
    if let Some(value) = input
        .strip_prefix("<@")
        .and_then(|value| value.strip_suffix('>'))
    {
        let user_id = value
            .split_once('|')
            .map(|(id, _)| id)
            .unwrap_or(value)
            .trim();
        if !(user_id.starts_with('U') || user_id.starts_with('W'))
            || !user_id.chars().all(|c| c.is_ascii_alphanumeric())
        {
            bail!("Slack user mention must use a Slack user ID");
        }
        return Ok(Some(format!("<@{user_id}>")));
    }

    if input.chars().all(|c| c.is_ascii_alphanumeric())
        && (input.starts_with('U') || input.starts_with('W'))
    {
        return Ok(Some(format!("<@{input}>")));
    }

    Ok(None)
}

fn normalize_user_group_mention(input: &str) -> Result<Option<String>> {
    if let Some(value) = input
        .strip_prefix("<!subteam^")
        .and_then(|value| value.strip_suffix('>'))
    {
        let group_id = value
            .split_once('|')
            .map(|(id, _)| id)
            .unwrap_or(value)
            .trim();
        if !is_slack_user_group_id(group_id) {
            bail!("Slack user group mention must use a Slack user group ID");
        }
        return Ok(Some(format!("<!subteam^{group_id}>")));
    }

    if is_slack_user_group_id(input) {
        return Ok(Some(format!("<!subteam^{input}>")));
    }

    Ok(None)
}

fn is_slack_user_group_id(input: &str) -> bool {
    input.len() > 1
        && input.starts_with('S')
        && input
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn slack_user_display_name(user: &SlackUser) -> &str {
    user.display_name
        .as_deref()
        .filter(|value| !value.is_empty())
        .or_else(|| user.real_name.as_deref().filter(|value| !value.is_empty()))
        .or(user.name.as_deref())
        .unwrap_or("-")
}

// ---- Entry point ----

pub async fn run(
    args: &OpsArgs,
    config: &Configuration,
    tenant_id: &str,
    config_flag: Option<&Path>,
    uses_api_key: bool,
) -> Result<()> {
    let api = ApiClient::new(config, tenant_id)?;

    match &args.command {
        OpsCommand::Deployments { command } => match command {
            OpsDeploymentsCommand::List { json } => run_deployments_list(&api, *json).await,
            OpsDeploymentsCommand::Get { id, json } => run_deployments_get(&api, id, *json).await,
        },
        OpsCommand::Reports { command } => match command {
            ReportsCommand::List { json } => run_reports_list(&api, *json).await,
            ReportsCommand::Get { run_id, json } => run_reports_get(&api, run_id, *json).await,
        },
        OpsCommand::CodingJobs { command } => match command {
            CodingJobsCommand::Run {
                repository_url,
                branch,
                prompt,
                resume_coding_job_id,
                timeout_seconds,
                sandbox,
                wait,
                wait_timeout_seconds,
                wait_interval_seconds,
                json,
            } => {
                run_coding_jobs_run(
                    &api,
                    repository_url.as_deref(),
                    branch.as_deref(),
                    prompt,
                    resume_coding_job_id.as_deref(),
                    *timeout_seconds,
                    sandbox.as_deref(),
                    *wait,
                    *wait_timeout_seconds,
                    *wait_interval_seconds,
                    *json,
                )
                .await
            }
            CodingJobsCommand::Create {
                provider,
                prompt,
                context_paths,
                cwd,
                repo,
                cloud_app,
                environment,
                output_profile,
                resume_session_id,
                agent_session_id,
                worker_id,
                use_worktree,
                auto_merge,
                codex_mode,
                wait,
                wait_timeout_seconds,
                wait_interval_seconds,
                json,
            } => {
                run_coding_jobs_create(
                    &api,
                    config_flag,
                    provider,
                    prompt,
                    context_paths,
                    cwd.as_deref(),
                    repo.as_deref(),
                    cloud_app.as_deref(),
                    environment,
                    output_profile.as_deref(),
                    resume_session_id.as_deref(),
                    agent_session_id.as_deref(),
                    worker_id.as_deref(),
                    *use_worktree,
                    *auto_merge,
                    codex_mode.as_deref(),
                    *wait,
                    *wait_timeout_seconds,
                    *wait_interval_seconds,
                    *json,
                )
                .await
            }
            CodingJobsCommand::List { json } => run_coding_jobs_list(&api, *json).await,
            CodingJobsCommand::Get {
                coding_job_id,
                json,
            } => run_coding_jobs_get(&api, coding_job_id, *json).await,
            CodingJobsCommand::Cancel { coding_job_id } => {
                run_coding_jobs_cancel(&api, coding_job_id).await
            }
            CodingJobsCommand::Providers { json } => run_coding_jobs_providers(&api, *json).await,
        },
        OpsCommand::Notify { command } => match command {
            NotifyCommand::Send {
                text,
                mentions,
                thread_key,
                json,
            } => {
                run_notify_send(
                    &api,
                    config_flag,
                    text,
                    mentions,
                    thread_key.as_deref(),
                    *json,
                )
                .await
            }
            NotifyCommand::React {
                thread_key,
                emoji,
                ts,
                json,
            } => run_notify_react(&api, thread_key, emoji, ts.as_deref(), *json).await,
            NotifyCommand::Users { bot_token: _, json } => run_notify_users(&api, *json).await,
        },
        // `main` dispatches this before tenant resolution; kept so the
        // match stays exhaustive. Sent to the Host tenant either way.
        OpsCommand::ErpReplays { command } => {
            crate::erp_replay_cli::run(command, config, uses_api_key).await
        }
        OpsCommand::Sentry { command } => match command {
            SentryCommand::Issues { command } => match command {
                SentryIssuesCommand::List {
                    project,
                    query,
                    limit,
                    json,
                } => {
                    run_sentry_issues_list(
                        &api,
                        project.as_deref(),
                        query.as_deref(),
                        *limit,
                        *json,
                    )
                    .await
                }
                SentryIssuesCommand::View { issue_id, json } => {
                    run_sentry_issue_view(&api, issue_id, *json).await
                }
                SentryIssuesCommand::Resolve { issue_id, json } => {
                    run_sentry_issue_resolve(&api, issue_id, *json).await
                }
                SentryIssuesCommand::Assign {
                    issue_id,
                    user,
                    json,
                } => run_sentry_issue_assign(&api, issue_id, user, *json).await,
                SentryIssuesCommand::Unresolve { issue_id, json } => {
                    run_sentry_issue_set_status(&api, issue_id, "unresolved", "reopened", *json)
                        .await
                }
                SentryIssuesCommand::Archive { issue_id, json } => {
                    run_sentry_issue_set_status(&api, issue_id, "ignored", "archived", *json).await
                }
                SentryIssuesCommand::Unassign { issue_id, json } => {
                    run_sentry_issue_unassign(&api, issue_id, *json).await
                }
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user_group(id: &str, name: &str, handle: &str, disabled: bool) -> SlackUserGroup {
        SlackUserGroup {
            id: id.to_string(),
            name: name.to_string(),
            handle: handle.to_string(),
            disabled,
        }
    }

    fn parse_mentions(inputs: &[&str]) -> Vec<ParsedMention> {
        inputs
            .iter()
            .map(|input| parse_mention(input).unwrap())
            .collect()
    }

    #[test]
    fn serializes_notification_mentions() {
        let request = SendNotificationRequest {
            text: "deploy complete".to_string(),
            mentions: vec!["U123".to_string(), "U456".to_string()],
            thread_key: None,
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "text": "deploy complete",
                "mentions": ["U123", "U456"],
            })
        );
    }

    #[test]
    fn omits_empty_notification_mentions() {
        let request = SendNotificationRequest {
            text: "deploy complete".to_string(),
            mentions: Vec::new(),
            thread_key: None,
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({ "text": "deploy complete" })
        );
    }

    #[test]
    fn serializes_notification_thread_key() {
        let request = SendNotificationRequest {
            text: "確認しました".to_string(),
            mentions: Vec::new(),
            thread_key: Some("deploy-1234".to_string()),
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "text": "確認しました",
                "thread_key": "deploy-1234",
            })
        );
    }

    #[test]
    fn omits_reaction_ts_when_absent() {
        let request = AddReactionRequest {
            thread_key: "deploy-1234".to_string(),
            emoji: "eyes".to_string(),
            ts: None,
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "thread_key": "deploy-1234",
                "emoji": "eyes",
            })
        );
    }

    #[test]
    fn serializes_reaction_target_ts() {
        let request = AddReactionRequest {
            thread_key: "deploy-1234".to_string(),
            emoji: ":white_check_mark:".to_string(),
            ts: Some("1754300000.000200".to_string()),
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "thread_key": "deploy-1234",
                "emoji": ":white_check_mark:",
                "ts": "1754300000.000200",
            })
        );
    }

    #[test]
    fn normalizes_slack_broadcast_mentions_without_bot_token() {
        let mentions = normalize_mentions(&["here".to_string(), "channel".to_string()]).unwrap();

        assert_eq!(mentions, vec!["<!here>", "<!channel>"]);
    }

    #[test]
    fn parses_mention_input_forms_without_resolving_names() {
        let cases = [
            ("@here", MentionInputKind::Broadcast, "<!here>"),
            ("<@U123|taka>", MentionInputKind::UserId, "<@U123>"),
            (
                "<!subteam^S123|platform>",
                MentionInputKind::UserGroupId,
                "<!subteam^S123>",
            ),
            ("S123", MentionInputKind::UserGroupId, "<!subteam^S123>"),
            ("@platform-team", MentionInputKind::Handle, "@platform-team"),
            (
                "Platform Team",
                MentionInputKind::NameOrAlias,
                "Platform Team",
            ),
            ("CEO", MentionInputKind::NameOrAlias, "CEO"),
            (
                "user@example.com",
                MentionInputKind::NameOrAlias,
                "user@example.com",
            ),
        ];

        for (input, kind, normalized) in cases {
            assert_eq!(
                parse_mention(input).unwrap(),
                ParsedMention {
                    kind,
                    normalized: normalized.to_string(),
                },
                "input: {input}"
            );
        }
    }

    #[test]
    fn treats_mixed_case_s_name_as_name_instead_of_raw_group_id() {
        assert_eq!(
            parse_mention("Sales").unwrap(),
            ParsedMention {
                kind: MentionInputKind::NameOrAlias,
                normalized: "Sales".to_string(),
            }
        );
    }

    #[test]
    fn normalizes_mixed_slack_mentions_and_dedupes_by_token() {
        let mentions = normalize_mentions(&[
            "<@U123|taka>".to_string(),
            "U123".to_string(),
            "@platform-team".to_string(),
            " @platform-team ".to_string(),
            "<!subteam^S123|platform>".to_string(),
            "S123".to_string(),
            "here".to_string(),
            "@here".to_string(),
            "CEO".to_string(),
            "CEO".to_string(),
        ])
        .unwrap();

        assert_eq!(
            mentions,
            vec![
                "<@U123>",
                "@platform-team",
                "<!subteam^S123>",
                "<!here>",
                "CEO",
            ]
        );
    }

    #[test]
    fn preserves_existing_mention_paths() {
        let mentions = normalize_mentions(&[
            "U123".to_string(),
            "@here".to_string(),
            "@channel".to_string(),
            "S123".to_string(),
            "on-call".to_string(),
        ])
        .unwrap();

        assert_eq!(
            mentions,
            vec![
                "<@U123>",
                "<!here>",
                "<!channel>",
                "<!subteam^S123>",
                "on-call",
            ]
        );
    }

    #[test]
    fn resolves_team_name_handle_and_id_then_dedupes_by_group_token() {
        let groups = vec![user_group("S123", "Platform Team", "platform-team", false)];
        let resolved = resolve_mentions_with_user_groups(
            parse_mentions(&[
                "Platform Team",
                "@PLATFORM-TEAM",
                "S123",
                "<!subteam^S123|platform-team>",
                "U123",
                "@here",
                "on-call",
            ]),
            &groups,
            &HashMap::new(),
        )
        .unwrap();

        assert_eq!(
            resolved,
            vec!["<!subteam^S123>", "<@U123>", "<!here>", "on-call"]
        );
    }

    #[test]
    fn ambiguous_team_name_lists_every_candidate_and_fails() {
        let groups = vec![
            user_group("S200", "Platform", "platform-emea", false),
            user_group("S100", "platform", "platform-apac", true),
        ];
        let err = resolve_mentions_with_user_groups(
            parse_mentions(&["Platform"]),
            &groups,
            &HashMap::new(),
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("is ambiguous"));
        assert!(err.contains("S100"));
        assert!(err.contains("@platform-apac"));
        assert!(err.contains("disabled"));
        assert!(err.contains("S200"));
        assert!(err.contains("@platform-emea"));
        assert!(err.contains("use @handle or a User Group ID"));
    }

    #[test]
    fn disabled_team_name_handle_and_id_fail_instead_of_succeeding_silently() {
        let groups = vec![user_group("S123", "Former Team", "former-team", true)];
        for input in ["Former Team", "@former-team", "<!subteam^S123>"] {
            let err = resolve_mentions_with_user_groups(
                parse_mentions(&[input]),
                &groups,
                &HashMap::new(),
            )
            .unwrap_err()
            .to_string();

            assert!(err.contains("Former Team"), "input: {input}, error: {err}");
            assert!(err.contains("S123"), "input: {input}, error: {err}");
            assert!(err.contains("is disabled"), "input: {input}, error: {err}");
            assert!(
                err.contains("notification was not sent"),
                "input: {input}, error: {err}"
            );
        }
    }

    #[test]
    fn unknown_team_handle_and_id_fail_before_send() {
        for input in ["@missing-team", "S999"] {
            let err =
                resolve_mentions_with_user_groups(parse_mentions(&[input]), &[], &HashMap::new())
                    .unwrap_err()
                    .to_string();

            assert!(
                err.contains("was not found"),
                "input: {input}, error: {err}"
            );
            assert!(
                err.contains("notification was not sent"),
                "input: {input}, error: {err}"
            );
        }
    }

    #[test]
    fn unmatched_plain_names_and_emails_keep_existing_server_resolution() {
        let resolved = resolve_mentions_with_user_groups(
            parse_mentions(&["Taka", "taka@example.com"]),
            &[],
            &HashMap::new(),
        )
        .unwrap();

        assert_eq!(resolved, vec!["Taka", "taka@example.com"]);
    }

    #[test]
    fn configured_project_alias_takes_precedence_over_team_name() {
        let groups = vec![user_group("S123", "on-call", "on-call-team", false)];
        let aliases = HashMap::from([(
            "on-call".to_string(),
            ConfiguredMentionAliasTarget::UserGroup("S123".to_string()),
        )]);
        let resolved =
            resolve_mentions_with_user_groups(parse_mentions(&["on-call"]), &groups, &aliases)
                .unwrap();

        assert_eq!(resolved, vec!["on-call"]);
    }

    #[test]
    fn configured_project_group_alias_rejects_disabled_target() {
        let groups = vec![user_group("S123", "Former Team", "former-team", true)];
        let aliases = HashMap::from([(
            "on-call".to_string(),
            ConfiguredMentionAliasTarget::UserGroup("S123".to_string()),
        )]);
        let err =
            resolve_mentions_with_user_groups(parse_mentions(&["on-call"]), &groups, &aliases)
                .unwrap_err()
                .to_string();

        assert!(err.contains("Former Team"));
        assert!(err.contains("is disabled"));
        assert!(err.contains("notification was not sent"));
    }

    #[test]
    fn deserializes_user_group_directory_contract_including_disabled() {
        let response: ListSlackUserGroupsResponse = serde_json::from_value(json!({
            "user_groups": [
                {
                    "id": "S123",
                    "name": "Platform Team",
                    "handle": "platform-team",
                    "disabled": false
                },
                {
                    "id": "S456",
                    "name": "Former Team",
                    "handle": "former-team",
                    "disabled": true
                }
            ]
        }))
        .unwrap();

        assert_eq!(response.user_groups.len(), 2);
        assert!(!response.user_groups[0].disabled);
        assert!(response.user_groups[1].disabled);
    }

    #[test]
    fn rejects_malformed_slack_mentions() {
        let err = normalize_mentions(&["<@CEO>".to_string()]).unwrap_err();

        assert!(err
            .to_string()
            .contains("Slack user mention must use a Slack user ID"));
    }

    #[test]
    fn display_name_prefers_display_then_real_then_name() {
        let user = SlackUser {
            id: "U123".to_string(),
            name: Some("fallback".to_string()),
            email: Some("user@example.com".to_string()),
            display_name: Some("display".to_string()),
            real_name: Some("real".to_string()),
        };

        assert_eq!(slack_user_display_name(&user), "display");
    }

    #[test]
    fn deserializes_tenant_slack_users_response() {
        let response: ListSlackUsersResponse = serde_json::from_value(json!({
            "users": [{
                "id": "U123",
                "name": "taka",
                "email": "taka@example.com",
                "display_name": "Taka",
                "real_name": "Takanori Fukuyama"
            }]
        }))
        .unwrap();

        assert_eq!(response.users.len(), 1);
        assert_eq!(response.users[0].id, "U123");
        assert_eq!(response.users[0].email.as_deref(), Some("taka@example.com"));
    }

    #[test]
    fn deserializes_sentry_issues_from_wrapped_and_bare_responses() {
        let wrapped: SentryIssueListResponse = serde_json::from_value(json!({
            "issues": [{
                "id": "12345",
                "shortId": "FIELDADMIN-1",
                "title": "TypeError",
                "count": 42,
                "userCount": "3",
                "firstSeen": "2026-07-01T00:00:00Z",
                "lastSeen": "2026-07-02T00:00:00Z",
                "assignedTo": {"email": "user@example.com"},
                "latestEvent": {"event_id": "evt_1", "timestamp": "2026-07-02T00:00:00Z"}
            }]
        }))
        .unwrap();
        let wrapped = sentry_issue_list_items(wrapped);
        assert_eq!(wrapped[0].short_id.as_deref(), Some("FIELDADMIN-1"));
        assert_eq!(sentry_value_label(wrapped[0].count.as_ref()), "42");
        assert_eq!(sentry_value_label(wrapped[0].user_count.as_ref()), "3");
        assert_eq!(
            sentry_assignee_label(wrapped[0].assigned_to.as_ref()),
            "user@example.com"
        );

        let bare: SentryIssueListResponse =
            serde_json::from_value(json!([{ "id": "12345", "title": "TypeError" }])).unwrap();
        assert_eq!(sentry_issue_list_items(bare).len(), 1);
    }

    #[test]
    fn preserves_sentry_latest_event_json_contract() {
        let response: SentryIssueResponse = serde_json::from_value(json!({
            "id": "7651276254",
            "latestEvent": {
                "eventID": "event-latest",
                "dateCreated": "2026-08-04T07:33:41Z",
                "level": "error",
                "message": "money_path_authz_denied",
                "tags": {
                    "event.name": "money_path_authz_denied",
                    "authz.money_path": "synthetic-path",
                    "authz.action": "synthetic:Action",
                    "authz.principal_kind": "user",
                    "authz.principal_role": "OWNER",
                    "authz.tenant_id": "tn_synthetic",
                    "authz.target_id": "target_synthetic",
                    "authz.deny_reason": "PermissionDenied",
                    "unrelated": "SYNTHETIC_SECRET_MUST_NOT_LEAK"
                },
                "request": {"data": "SYNTHETIC_SECRET_MUST_NOT_LEAK"}
            }
        }))
        .unwrap();

        let serialized = serde_json::to_value(response).unwrap();

        assert_eq!(
            serialized["latest_event"],
            json!({
                "id": null,
                "event_id": "event-latest",
                "title": null,
                "message": "money_path_authz_denied",
                "timestamp": "2026-08-04T07:33:41Z",
                "level": "error",
                "tags": {
                    "event.name": "money_path_authz_denied",
                    "authz.money_path": "synthetic-path",
                    "authz.action": "synthetic:Action",
                    "authz.principal_kind": "user",
                    "authz.principal_role": "OWNER",
                    "authz.tenant_id": "tn_synthetic",
                    "authz.target_id": "target_synthetic",
                    "authz.deny_reason": "PermissionDenied"
                }
            })
        );
        assert!(!serialized
            .to_string()
            .contains("SYNTHETIC_SECRET_MUST_NOT_LEAK"));
    }

    #[test]
    fn serializes_sentry_assign_request() {
        let request = SentryAssignRequest {
            user: "user@example.com".to_string(),
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({ "user": "user@example.com" })
        );
    }
}
