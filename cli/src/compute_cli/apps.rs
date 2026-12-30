use super::*;
use crate::iac_cli::{is_unknown_field_error, notice_lines};
use anyhow::Context;

const DOCUMENT_TENANT_ID_KEY: &str = "__tachyonDocumentTenantId";

// --- Apps subcommands ---

#[derive(Debug, Clone, Subcommand)]
pub enum AppsCommand {
    /// List all compute apps
    List {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Get details of a compute app
    Get {
        /// App ID or name
        app_id: Option<String>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Update a compute app
    Update {
        /// App ID (must be specified explicitly)
        app_id: String,
        /// GitHub App connection ID; pass an empty string to clear
        #[arg(long)]
        connection_id: String,
        /// Apply the update after reviewing the displayed app and connection
        #[arg(long)]
        yes: bool,
    },
    /// Delete a compute app
    Delete {
        /// App ID or name
        app_id: Option<String>,
    },
    /// Create or update compute apps from tachyon.yml
    Apply {
        /// Manifest file path
        #[arg(short = 'f', long, default_value = "tachyon.yml")]
        file: PathBuf,
        /// App name to select from a multi-app CloudApps manifest
        #[arg(long)]
        app: Option<String>,
        /// Target environment label for this apply operation
        #[arg(long, default_value = "sandbox")]
        environment: String,
        /// Change-control approval token for protected production applies.
        ///
        /// Optional for self-tenant applies (authorized server-side by
        /// tenant permissions). Required by the server for applies to
        /// change-control protected tenants. The token is verified
        /// fail-fast, forwarded to the server as a dedicated header, and
        /// never printed.
        #[arg(
            long = "change-control-token",
            env = "TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN",
            hide_env_values = true
        )]
        change_control_token: Option<String>,
        /// Reconcile only one app's production release-check contract
        #[arg(long)]
        release_checks_only: bool,
        /// Preview changes without mutating Cloud Apps
        #[arg(long)]
        dry_run: bool,
        /// Delete the tenant's apps that the manifest no longer declares.
        ///
        /// Without this flag apply only lists them. With it, apply asks
        /// y/N before deleting; a non-interactive run refuses unless
        /// --auto-approve is also given.
        #[arg(long, conflicts_with_all = ["app", "release_checks_only"])]
        prune: bool,
        /// Delete the apps --prune lists without asking
        #[arg(long, requires = "prune")]
        auto_approve: bool,
    },
    /// Re-sync manifest secret references from server-side sources of truth
    SyncSecrets {
        /// Manifest file path
        #[arg(short = 'f', long, default_value = "tachyon.yml")]
        file: PathBuf,
        /// App name to select from a multi-app CloudApps manifest
        #[arg(long)]
        app: Option<String>,
        /// Target environment label for this sync operation
        #[arg(long)]
        environment: String,
        /// Preview the sync request without mutating Cloud Apps
        #[arg(long)]
        dry_run: bool,
    },
    /// Generate a user feedback report for a compute app
    Feedback(FeedbackArgs),
}

#[derive(Debug, Clone, Args)]
pub struct FeedbackArgs {
    /// App ID or name the feedback is about.
    pub app_id: String,
    /// Feedback body from the user.
    #[arg(long, short = 'm')]
    pub message: String,
    /// Feedback kind.
    #[arg(long, value_enum, default_value_t = FeedbackKind::Other)]
    pub kind: FeedbackKind,
    /// Feedback severity.
    #[arg(long, value_enum, default_value_t = FeedbackSeverity::Medium)]
    pub severity: FeedbackSeverity,
    /// URL where the user observed the issue or request.
    #[arg(long)]
    pub url: Option<String>,
    /// Build ID related to the feedback.
    #[arg(long)]
    pub build_id: Option<String>,
    /// Deployment ID related to the feedback.
    #[arg(long)]
    pub deployment_id: Option<String>,
    /// Optional contact information for follow-up.
    #[arg(long)]
    pub contact: Option<String>,
    /// Additional KEY=VALUE metadata. Secret-like keys are rejected.
    #[arg(long = "metadata")]
    pub metadata: Vec<String>,
    /// Emit a JSON payload instead of Markdown.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackKind {
    Bug,
    Feature,
    Question,
    Other,
}

impl std::fmt::Display for FeedbackKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            Self::Bug => "bug",
            Self::Feature => "feature",
            Self::Question => "question",
            Self::Other => "other",
        };
        f.write_str(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackSeverity {
    Low,
    Medium,
    High,
    Critical,
}

impl std::fmt::Display for FeedbackSeverity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        };
        f.write_str(value)
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct FeedbackPayload {
    pub(super) app_id: String,
    pub(super) operator_id: String,
    pub(super) kind: FeedbackKind,
    pub(super) severity: FeedbackSeverity,
    pub(super) message: String,
    pub(super) url: Option<String>,
    pub(super) build_id: Option<String>,
    pub(super) deployment_id: Option<String>,
    pub(super) contact: Option<String>,
    pub(super) metadata: BTreeMap<String, String>,
    pub(super) created_at: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct ListAppsResponse {
    pub(super) apps: Vec<AppResponse>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct AppResponse {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) framework: Option<String>,
    #[serde(default)]
    pub(super) repository_url: Option<String>,
    #[serde(default)]
    pub(super) repository_owner: Option<String>,
    #[serde(default)]
    pub(super) repository_name: Option<String>,
    #[serde(default)]
    pub(super) default_branch: Option<String>,
    #[serde(default)]
    pub(super) deployment_target: Option<String>,
    #[serde(default)]
    pub(super) connection_id: Option<String>,
    #[serde(default)]
    pub(super) root_directory: Option<String>,
    #[serde(default)]
    pub(super) docker_context: Option<String>,
    #[serde(default)]
    pub(super) build_command: Option<String>,
    #[serde(default)]
    pub(super) install_command: Option<String>,
    #[serde(default)]
    pub(super) output_directory: Option<String>,
    #[serde(default)]
    pub(super) node_version: Option<String>,
    #[serde(default)]
    pub(super) buildspec_strategy: Option<String>,
    #[serde(default)]
    pub(super) tier: Option<String>,
    #[serde(default)]
    pub(super) subnet: Option<String>,
    /// Lambda memory in MiB the app has. `None` means the per-framework
    /// default. Read back so `plan` can tell a declaration that took from one
    /// that did not: a field missing here never equals what the manifest
    /// says, so every apply would report it as changed forever.
    #[serde(default)]
    pub(super) lambda_memory_size: Option<i64>,
    /// Lambda invocation timeout in seconds the app has. `None` means the
    /// per-framework default.
    #[serde(default)]
    pub(super) lambda_timeout: Option<i64>,
    #[serde(default)]
    pub(super) watch_paths: Option<Vec<String>>,
    #[serde(default)]
    pub(super) paths_ignore: Option<Vec<String>>,
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) created_at: Option<String>,
    #[serde(default)]
    pub(super) updated_at: Option<String>,
}

pub(super) async fn run_apps_list(api: &ApiClient, json: bool) -> Result<()> {
    let resp: ListAppsResponse = api.get("/v1/compute/apps").await?;
    if json {
        return print_json(&resp.apps);
    }
    if resp.apps.is_empty() {
        println!("No apps found.");
        return Ok(());
    }
    println!(
        "{:<28}  {:<24}  {:<12}  {:<10}  CREATED AT",
        "ID", "NAME", "FRAMEWORK", "STATUS"
    );
    println!(
        "{:-<28}  {:-<24}  {:-<12}  {:-<10}  {:-<19}",
        "", "", "", "", ""
    );
    for app in &resp.apps {
        println!(
            "{:<28}  {:<24}  {:<12}  {:<10}  {}",
            app.id,
            truncate(&app.name, 24),
            app.framework.as_deref().unwrap_or("-"),
            app.status.as_deref().unwrap_or("-"),
            app.created_at
                .as_deref()
                .map(format_created_at)
                .unwrap_or_else(|| "-".to_string()),
        );
    }
    Ok(())
}

pub(super) async fn run_apps_get(api: &ApiClient, app_id: &str, json: bool) -> Result<()> {
    let app: AppResponse = api.get(&format!("/v1/compute/apps/{app_id}")).await?;
    if json {
        return print_json(&app);
    }
    println!("ID:         {}", app.id);
    println!("Name:       {}", app.name);
    println!("Framework:  {}", app.framework.as_deref().unwrap_or("-"));
    println!(
        "Repository: {}",
        app.repository_url.as_deref().unwrap_or("-")
    );
    println!("Status:     {}", app.status.as_deref().unwrap_or("-"));
    println!(
        "Created:    {}",
        app.created_at
            .as_deref()
            .map(format_created_at)
            .unwrap_or_else(|| "-".to_string())
    );
    println!(
        "Updated:    {}",
        app.updated_at
            .as_deref()
            .map(format_created_at)
            .unwrap_or_else(|| "-".to_string())
    );
    Ok(())
}

#[derive(Debug, Serialize)]
struct UpdateAppRequest<'a> {
    connection_id: &'a str,
}

fn display_current_connection(connection_id: Option<&str>) -> &str {
    connection_id
        .filter(|id| !id.is_empty())
        .unwrap_or("<none>")
}

fn display_requested_connection(connection_id: &str) -> &str {
    if connection_id.is_empty() {
        "<clear>"
    } else {
        connection_id
    }
}

pub(super) async fn run_apps_update(
    api: &ApiClient,
    app_id: &str,
    connection_id: &str,
    yes: bool,
) -> Result<()> {
    let app: AppResponse = api.get(&format!("/v1/compute/apps/{app_id}")).await?;
    let current_connection = app.connection_id.as_deref().unwrap_or_default();

    println!("App:                  {} ({})", app.name, app.id);
    println!(
        "Current connection:   {}",
        display_current_connection(app.connection_id.as_deref())
    );
    println!(
        "Requested connection: {}",
        display_requested_connection(connection_id)
    );

    if current_connection == connection_id {
        println!();
        println!("No update needed; the app already has the requested connection.");
        return Ok(());
    }

    if !yes {
        println!();
        println!("No changes made. Re-run with --yes after verifying the app and connection.");
        return Ok(());
    }

    let updated: AppResponse = api
        .patch(
            &format!("/v1/apps/{app_id}"),
            &UpdateAppRequest { connection_id },
        )
        .await?;

    println!();
    println!(
        "Updated connection for {} ({}): {}",
        updated.name,
        updated.id,
        display_current_connection(updated.connection_id.as_deref())
    );
    Ok(())
}

pub(super) async fn run_apps_delete(api: &ApiClient, app_id: &str) -> Result<()> {
    let app_name = api
        .get::<AppResponse>(&format!("/v1/compute/apps/{app_id}"))
        .await
        .ok()
        .map(|app| app.name);
    delete_app(api, app_id, app_name.as_deref()).await?;
    println!("App {app_id} deleted.");
    Ok(())
}

/// The one way the CLI deletes a Cloud App: `apps delete` and
/// `apps apply --prune` both come through here.
async fn delete_app(api: &ApiClient, app_id: &str, app_name: Option<&str>) -> Result<()> {
    api.delete(&format!("/v1/compute/apps/{app_id}"))
        .await
        .map_err(|error| anyhow!(delete_failure_message(app_id, app_name, &error.to_string())))
}

/// Says what a failed delete left behind and how to finish it.
///
/// The server marks the app deleted before it tears down provider
/// resources, so after a cleanup failure the app is gone from `apps list`
/// while those resources remain. Retrying by ID (not name) resumes the
/// cleanup.
fn delete_failure_message(app_id: &str, app_name: Option<&str>, error: &str) -> String {
    let label = match app_name {
        Some(name) => format!("{name} ({app_id})"),
        None => app_id.to_string(),
    };
    let mut message = format!(
        "deleting app {label} did not finish: {error}\n\
         The app may already be hidden from `tachyon compute apps list` while some of its \
         resources remain on the provider.\n\
         Retry with the ID (the name no longer resolves): tachyon compute apps delete {app_id}"
    );
    if error.contains("8000076") {
        let project = app_name.unwrap_or("<pages-project-name>");
        message.push_str(&format!(
            "\nCloudflare refused to delete Pages project {project} because it has too many \
             deployments (code 8000076). Delete its old deployments first, then retry:\n  \
             wrangler pages deployment list --project-name {project}\n  \
             wrangler pages deployment delete <deployment-id> --project-name {project}\n  \
             tachyon compute apps delete {app_id}"
        ));
    }
    message
}

/// Apps the tenant has that the manifest does not declare: what
/// `apps apply --prune` would delete.
fn undeclared_apps<'a>(live: &'a [AppResponse], declared: &BTreeSet<&str>) -> Vec<&'a AppResponse> {
    live.iter()
        .filter(|app| !declared.contains(app.name.as_str()))
        .collect()
}

fn app_kind(app: &AppResponse) -> String {
    let target = app.deployment_target.as_deref().unwrap_or("-");
    match app.framework.as_deref() {
        Some(framework) => format!("{target}/{framework}"),
        None => target.to_string(),
    }
}

/// What apply does with apps the tenant has but the manifest does not
/// declare.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct UndeclaredAppsMode {
    pub(crate) prune: bool,
    pub(crate) auto_approve: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum PruneDecision {
    /// List only; nothing is deleted.
    ListOnly,
    Delete,
    /// Refuse before mutating anything: deleting needs an answer that
    /// cannot be asked here.
    RefuseNonInteractive,
    Ask,
}

fn prune_decision(
    prune: bool,
    auto_approve: bool,
    dry_run: bool,
    interactive: bool,
) -> PruneDecision {
    match (prune && !dry_run, auto_approve, interactive) {
        (false, _, _) => PruneDecision::ListOnly,
        (true, true, _) => PruneDecision::Delete,
        (true, false, true) => PruneDecision::Ask,
        (true, false, false) => PruneDecision::RefuseNonInteractive,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UndeclaredApp {
    id: String,
    name: String,
    kind: String,
}

fn print_undeclared_apps(apps: &[UndeclaredApp], manifest_label: &str, prune: bool, dry_run: bool) {
    println!();
    if apps.is_empty() {
        println!("Not in {manifest_label}: <none>");
        return;
    }
    println!(
        "To delete (in this tenant, not in {manifest_label}): {}",
        apps.len()
    );
    for app in apps {
        println!("  - {} ({})  kind={}", app.name, app.id, app.kind);
    }
    if !prune {
        println!("  next: re-run with --prune to delete them (asks y/N; --auto-approve skips the question)");
    } else if dry_run {
        println!("  next: re-run without --dry-run to delete them");
    }
}

async fn prune_undeclared_apps(api: &ApiClient, apps: &[UndeclaredApp]) -> Result<usize> {
    let mut failures = Vec::new();
    let mut deleted = 0;
    for app in apps {
        match delete_app(api, &app.id, Some(&app.name)).await {
            Ok(()) => {
                deleted += 1;
                println!("DELETED {} ({})", app.name, app.id);
            }
            Err(error) => {
                println!("FAILED  {} ({})", app.name, app.id);
                failures.push(error.to_string());
            }
        }
    }
    if failures.is_empty() {
        Ok(deleted)
    } else {
        Err(anyhow!(
            "{deleted}/{} undeclared apps deleted; {} failed:\n{}",
            apps.len(),
            failures.len(),
            failures.join("\n")
        ))
    }
}

fn confirm_prune(count: usize) -> Result<bool> {
    eprint!("Delete these {count} app(s)? This cannot be undone. [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

#[derive(Debug, PartialEq, Eq)]
enum ApplyAction {
    Create,
    Update,
    NoChange,
}

struct AppApplyPlan {
    name: String,
    body: Value,
    env_plan: EnvPlan,
    iac_manifest: Option<Value>,
    sentry_plan: Option<SentryIntegrationPlan>,
    runner_backend: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BuildRunnerBackendAvailabilityResponse {
    default_backend: Option<String>,
    backends: Vec<BuildRunnerBackendStatusResponse>,
}

#[derive(Debug, Deserialize)]
struct BuildRunnerBackendStatusResponse {
    backend: String,
    available: bool,
}

#[derive(Debug, Serialize)]
struct InternalServiceRefsPreflightRequest {
    environment: String,
    pr_number: Option<i32>,
    refs: Vec<InternalServiceRefsPreflightEntry>,
}

#[derive(Debug, Serialize)]
struct InternalServiceRefsPreflightEntry {
    app_name: String,
    env_var_name: String,
    internal_service_app: String,
    field: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InternalServiceRefsPreflightResponse {
    checked: usize,
}

#[derive(Debug, Default)]
pub(crate) struct EnvPlan {
    pub(super) plain: Vec<SetEnvVarEntry>,
    pub(super) secret_refs: Vec<SecretEnvRef>,
    pub(super) server_managed_credentials: Vec<ServerManagedCredentialRef>,
    pub(super) internal_service_refs: Vec<InternalServiceRefPlan>,
    pub(super) sentry_integrations: Vec<SentryIntegrationPlan>,
}

#[derive(Debug)]
pub(super) struct SecretEnvRef {
    pub(super) key: String,
    pub(super) target: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ServerManagedCredentialRef {
    pub(super) key: String,
    pub(super) target: String,
    pub(super) source: ServerManagedCredentialSource,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct InternalServiceRefPlan {
    pub(super) key: String,
    pub(super) app_name: String,
    pub(super) field: Option<String>,
}

/// Server-managed credential source accepted by `tachyon compute apps apply`.
///
/// The CLI does not resolve these references locally. It preserves the
/// selected `CloudApp` manifest and asks the server-side IaC apply path to
/// materialize the final app-env secret. Keeping this as an enum avoids
/// carrying `"databaseRef"` / `"oauth2ClientRef"` / `"storageRef"` string
/// literals through planner logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ServerManagedCredentialSource {
    /// `valueFrom.databaseRef`
    Database,
    /// `valueFrom.oauth2ClientRef`
    OAuth2Client,
    /// `valueFrom.storageRef`
    Storage,
}

impl ServerManagedCredentialSource {
    /// Returns the manifest field name used for display and diagnostics.
    fn as_str(self) -> &'static str {
        match self {
            Self::Database => "databaseRef",
            Self::OAuth2Client => "oauth2ClientRef",
            Self::Storage => "storageRef",
        }
    }
}

impl std::fmt::Display for ServerManagedCredentialSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SentryIntegrationPlan {
    pub(super) project: String,
    pub(super) provider: String,
    pub(super) env_vars: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct SyncSecretsRequest {
    pub(super) app_name: String,
    pub(super) environment: String,
    pub(super) manifest_kind: String,
    pub(super) refs: Vec<SyncSecretRef>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct SyncSecretRef {
    pub(super) key: String,
    pub(super) target: String,
    pub(super) source: String,
    #[serde(rename = "sourceRef")]
    pub(super) source_ref: Value,
}

#[derive(Debug, Deserialize)]
struct SyncSecretsResponse {
    #[serde(default)]
    synced: usize,
    #[serde(default)]
    skipped: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ListIntegrationsResponse {
    integrations: Vec<IntegrationInfo>,
}

#[derive(Debug, Deserialize)]
struct IntegrationInfo {
    provider: String,
    is_enabled: bool,
    #[serde(default)]
    requires_setup: bool,
}

#[derive(Debug, Deserialize)]
struct ListConnectionsResponse {
    connections: Vec<IntegrationConnection>,
}

#[derive(Debug, Deserialize)]
struct IntegrationConnection {
    provider: String,
    status: String,
}

pub(crate) struct AppsApplyInput<'a> {
    pub(crate) api: &'a ApiClient,
    pub(crate) tenant_id: &'a str,
    pub(crate) file: &'a Path,
    pub(crate) selected_app: Option<&'a str>,
    pub(crate) environment: &'a str,
    pub(crate) change_control_token: Option<&'a str>,
    pub(crate) release_checks_only: bool,
    pub(crate) dry_run: bool,
    /// `None` skips the undeclared-app check (an apply limited to one app,
    /// or one of several manifests that share a tenant).
    pub(crate) undeclared: Option<UndeclaredAppsMode>,
}

pub(crate) async fn run_apps_apply(input: AppsApplyInput<'_>) -> Result<()> {
    let AppsApplyInput {
        api,
        tenant_id,
        file,
        selected_app,
        environment,
        change_control_token,
        release_checks_only,
        dry_run,
        undeclared,
    } = input;
    let manifest = load_cloud_apps_manifest(file)?;
    let manifest_label = file.display().to_string();
    run_apps_apply_manifest(AppsApplyManifestInput {
        api,
        tenant_id,
        manifest: &manifest,
        manifest_label: &manifest_label,
        selected_app,
        environment,
        change_control_token,
        release_checks_only,
        dry_run,
        undeclared,
    })
    .await
}

pub(crate) struct AppsApplyManifestInput<'a> {
    pub(crate) api: &'a ApiClient,
    pub(crate) tenant_id: &'a str,
    pub(crate) manifest: &'a Value,
    pub(crate) manifest_label: &'a str,
    pub(crate) selected_app: Option<&'a str>,
    pub(crate) environment: &'a str,
    pub(crate) change_control_token: Option<&'a str>,
    pub(crate) release_checks_only: bool,
    pub(crate) dry_run: bool,
    /// `None` skips the undeclared-app check (an apply limited to one app,
    /// or one of several manifests that share a tenant).
    pub(crate) undeclared: Option<UndeclaredAppsMode>,
}

pub(crate) async fn run_apps_apply_manifest(input: AppsApplyManifestInput<'_>) -> Result<()> {
    let AppsApplyManifestInput {
        api,
        tenant_id,
        manifest,
        manifest_label,
        selected_app,
        environment,
        change_control_token,
        release_checks_only,
        dry_run,
        undeclared,
    } = input;

    if release_checks_only && !is_production_environment(environment) {
        return Err(anyhow!(
            "--release-checks-only requires --environment production"
        ));
    }
    require_production_apply_approval(environment, change_control_token, dry_run)?;

    if release_checks_only {
        return run_release_checks_only(
            api,
            tenant_id,
            manifest,
            manifest_label,
            selected_app,
            change_control_token,
            dry_run,
        )
        .await;
    }

    let entries = select_app_entries(manifest, selected_app)?;
    let plans = build_app_apply_plans(entries, tenant_id, environment)?;
    preflight_build_runner_backends(api, &plans).await?;
    preflight_internal_service_refs(api, environment, &plans).await?;
    if plans.iter().any(|plan| plan.sentry_plan.is_some()) {
        validate_sentry_integration(api).await?;
    }
    let live: ListAppsResponse = api.get("/v1/compute/apps").await?;
    let undeclared = match undeclared {
        Some(mode) if selected_app.is_none() => {
            let declared = plans
                .iter()
                .map(|plan| plan.name.as_str())
                .collect::<BTreeSet<_>>();
            let apps = undeclared_apps(&live.apps, &declared)
                .into_iter()
                .map(|app| UndeclaredApp {
                    id: app.id.clone(),
                    name: app.name.clone(),
                    kind: app_kind(app),
                })
                .collect::<Vec<_>>();
            let decision = if apps.is_empty() {
                PruneDecision::ListOnly
            } else {
                prune_decision(
                    mode.prune,
                    mode.auto_approve,
                    dry_run,
                    io::stdin().is_terminal(),
                )
            };
            if decision == PruneDecision::RefuseNonInteractive {
                return Err(anyhow!(
                    "--prune would delete {} app(s) not in {manifest_label} ({}); refusing without \
                     confirmation in a non-interactive run. Nothing was changed. Pass \
                     --auto-approve to delete them, or drop --prune.",
                    apps.len(),
                    apps.iter()
                        .map(|app| app.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            Some((mode, apps, decision))
        }
        _ => None,
    };

    println!("Manifest:    {manifest_label}");
    println!("Environment: {environment}");
    println!(
        "Effective environment: {}",
        manifest_environment_key(environment)
    );
    println!("Mode:        {}", if dry_run { "dry-run" } else { "apply" });
    println!();

    let mut created = 0;
    let mut updated = 0;
    let mut unchanged = 0;
    let total_apps = plans.len();
    for (index, plan) in plans.into_iter().enumerate() {
        let fully_completed = index;
        let app_position = index + 1;
        let existing = live.apps.iter().find(|app| app.name == plan.name);
        let api_body = app_api_body_with_clears(existing, &plan.body);
        let (action, changed_fields) = classify_app_action(existing, &api_body);
        let app_id = match (existing, &action, dry_run) {
            (Some(app), ApplyAction::Update, false) => {
                let updated: AppResponse = api
                    .patch(&format!("/v1/compute/apps/{}", app.id), &api_body)
                    .await
                    .with_context(|| {
                        app_apply_failure_context(
                            &plan.name,
                            app_position,
                            total_apps,
                            fully_completed,
                        )
                    })?;
                updated.id
            }
            (Some(app), _, _) => app.id.clone(),
            (None, ApplyAction::Create, false) => {
                let created: AppResponse = api
                    .post("/v1/compute/apps", &api_body)
                    .await
                    .with_context(|| {
                        app_apply_failure_context(
                            &plan.name,
                            app_position,
                            total_apps,
                            fully_completed,
                        )
                    })?;
                created.id
            }
            (None, _, true) => "<new app>".to_string(),
            (None, _, false) => unreachable!(),
        };

        let has_iac_env_refs = plan.iac_manifest.is_some();
        let mut notices = Vec::new();
        let (env_changed, mut missing_secrets) =
            apply_env_plan(api, &app_id, &plan.env_plan, dry_run)
                .await
                .with_context(|| {
                    app_apply_failure_context(&plan.name, app_position, total_apps, fully_completed)
                })?;
        if has_iac_env_refs {
            if dry_run {
                missing_secrets.clear();
            } else {
                let manifest = plan
                    .iac_manifest
                    .as_ref()
                    .ok_or_else(|| anyhow!("missing CloudApp IaC manifest for {}", plan.name))
                    .with_context(|| {
                        app_apply_failure_context(
                            &plan.name,
                            app_position,
                            total_apps,
                            fully_completed,
                        )
                    })?;
                notices =
                    apply_compute_cloud_app_manifest(api, manifest, false, change_control_token)
                        .await
                        .with_context(|| {
                            app_apply_failure_context(
                                &plan.name,
                                app_position,
                                total_apps,
                                fully_completed,
                            )
                        })?;
                missing_secrets =
                    find_missing_secret_refs(api, &app_id, &plan.env_plan.secret_refs)
                        .await
                        .with_context(|| {
                            app_apply_failure_context(
                                &plan.name,
                                app_position,
                                total_apps,
                                fully_completed,
                            )
                        })?;
            }
        }
        match action {
            ApplyAction::Create => created += 1,
            ApplyAction::Update => updated += 1,
            ApplyAction::NoChange => unchanged += 1,
        }
        let label = match action {
            ApplyAction::Create => "CREATED",
            ApplyAction::Update => "UPDATED",
            ApplyAction::NoChange => "UNCHANGED",
        };
        println!("{label} {} ({app_id})", plan.name);
        println!("  environment: {environment}");
        println!("  manifest:    {manifest_label}");
        if changed_fields.is_empty() {
            println!("  changed:     <none>");
        } else {
            println!("  changed:     {}", changed_fields.join(", "));
        }
        if !env_changed.is_empty() {
            println!("  env:         {}", env_changed.join(", "));
        }
        if has_iac_env_refs {
            let refs = plan
                .env_plan
                .server_managed_credentials
                .iter()
                .map(|credential| {
                    format!(
                        "{}({}; {})",
                        credential.key, credential.target, credential.source
                    )
                })
                .collect::<Vec<_>>();
            let secret_refs = plan
                .env_plan
                .secret_refs
                .iter()
                .map(|secret| format!("{}({}; path)", secret.key, secret.target))
                .collect::<Vec<_>>();
            let internal_refs = plan
                .env_plan
                .internal_service_refs
                .iter()
                .map(|reference| {
                    format!("{}(internalService:{})", reference.key, reference.app_name)
                })
                .collect::<Vec<_>>();
            let refs = refs
                .into_iter()
                .chain(secret_refs)
                .chain(internal_refs)
                .collect::<Vec<_>>();
            println!("  managed env: {}", refs.join(", "));
            if dry_run {
                println!("  next:        run without --dry-run to save/apply the CloudApp manifest server-side");
            } else {
                println!("  iac:         applied server-managed env refs");
            }
        }
        if let Some(sentry) = &plan.sentry_plan {
            println!(
                "  sentry:      project={} provider={} env={}",
                sentry.project,
                sentry.provider,
                sentry.env_vars.join(", ")
            );
        }
        if !missing_secrets.is_empty() {
            println!("  missing secrets: {}", missing_secrets.join(", "));
            println!("  next:        tachyon compute env set {app_id} KEY=<value>");
        }
        for notice in notices {
            println!("  {notice}");
        }
    }

    println!();
    println!("Summary: {created} created, {updated} updated, {unchanged} unchanged");

    if let Some((mode, apps, decision)) = undeclared {
        print_undeclared_apps(&apps, manifest_label, mode.prune, dry_run);
        let delete = match decision {
            PruneDecision::ListOnly | PruneDecision::RefuseNonInteractive => false,
            PruneDecision::Delete => true,
            PruneDecision::Ask => confirm_prune(apps.len())?,
        };
        if matches!(decision, PruneDecision::Ask) && !delete {
            println!("Not deleted.");
        }
        if delete {
            let deleted = prune_undeclared_apps(api, &apps).await?;
            println!("Pruned: {deleted} deleted");
        }
    }
    Ok(())
}

fn app_apply_failure_context(
    app_name: &str,
    app_position: usize,
    total_apps: usize,
    fully_completed: usize,
) -> String {
    let remaining = total_apps.saturating_sub(fully_completed);
    format!(
        "Cloud Apps apply stopped: fully completed {fully_completed}/{total_apps} apps; \
         failed app {app_name} ({app_position}/{total_apps}) may be partially applied; \
         remaining incomplete apps: {remaining}. Re-run the same apply command to resume safely."
    )
}

async fn run_release_checks_only(
    api: &ApiClient,
    tenant_id: &str,
    manifest: &Value,
    manifest_label: &str,
    selected_app: Option<&str>,
    change_control_token: Option<&str>,
    dry_run: bool,
) -> Result<()> {
    let entry = select_release_checks_entry(manifest, selected_app)?;
    let app_name = entry
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("app entry is missing name"))?;
    let release_check_count = entry
        .get("production")
        .and_then(|production| production.get("requiredReleaseChecks"))
        .map(|checks| {
            checks
                .as_array()
                .map(Vec::len)
                .ok_or_else(|| anyhow!("production.requiredReleaseChecks must be an array"))
        })
        .transpose()?
        .unwrap_or_default();
    let iac_manifest = cloud_app_manifest_for_iac(&entry, tenant_id)?;

    println!("Manifest:       {manifest_label}");
    println!("Environment:    production");
    println!("App:            {app_name}");
    println!(
        "Mode:           {}",
        if dry_run { "dry-run" } else { "apply" }
    );
    println!("Release checks: {release_check_count}");

    if dry_run {
        println!("No API request sent.");
        return Ok(());
    }

    let notices =
        apply_compute_cloud_app_manifest(api, &iac_manifest, true, change_control_token).await?;
    println!("Release-check contract reconciled for {app_name}.");
    for notice in notices {
        println!("{notice}");
    }
    Ok(())
}

fn select_release_checks_entry(manifest: &Value, selected_app: Option<&str>) -> Result<Value> {
    let entry = select_exactly_one_app_entry(manifest, selected_app, "release-checks-only apply")?;
    crate::manifest::validate::validate_cloud_app_cache_declarations(&entry)?;
    Ok(entry)
}

/// Fail-fast verification of an optional change-control approval token
/// for production Cloud App applies (ADR 0011 Layer 2).
///
/// Since PLT-3047, a token is no longer unconditionally required for
/// production applies: self-tenant applies are authorized server-side by
/// the caller's `iac:ApplyManifest` / `iac:SaveManifest` permissions,
/// and protected operations are enforced server-side (ADR 0011 Layer 1,
/// fail closed). This client-side check therefore only:
///
/// - verifies a token *when one is provided* (structure, claims,
///   environment binding, expiry, and — when
///   `TACHYON_CHANGE_CONTROL_VERIFICATION_KEY` is configured — the
///   HMAC-SHA256 signature), failing fast before any API write, and
/// - prints a notice when no token is provided so operators of
///   protected tenants learn about the server-side gate up front.
///
/// It is NOT an authorization boundary and never logs the token value.
fn require_production_apply_approval(
    environment: &str,
    change_control_token: Option<&str>,
    dry_run: bool,
) -> Result<()> {
    if dry_run || !is_production_environment(environment) {
        return Ok(());
    }

    let Some(token) = change_control_token
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        eprintln!(
            "note: no change-control token provided; production apply is \
             authorized server-side by your tenant permissions. Applies to \
             change-control protected tenants will be rejected without an \
             approval token."
        );
        return Ok(());
    };

    // Key access (env) and clock stay in this thin wrapper; the verification
    // logic is pure and unit-tested in the `change_control` module.
    let verification_key = std::env::var(change_control::VERIFICATION_KEY_ENV)
        .ok()
        .filter(|key| !key.is_empty());
    let now_unix = chrono::Utc::now().timestamp();

    let verified = change_control::verify_change_control_token(
        token,
        environment,
        verification_key.as_deref().map(str::as_bytes),
        now_unix,
    )?;

    if verified.signature_verified {
        eprintln!(
            "change-control approval verified (ref: {})",
            verified.approval_ref
        );
    } else {
        // No verification key configured: the token is structurally valid,
        // unexpired, and environment-scoped, but its signature was NOT
        // checked. The authoritative signature check happens server-side.
        eprintln!(
            "warning: change-control token accepted WITHOUT signature verification \
             (ref: {}); set {} to enforce tamper-evident approval locally. \
             The authoritative check happens server-side.",
            verified.approval_ref,
            change_control::VERIFICATION_KEY_ENV
        );
    }

    Ok(())
}

fn is_production_environment(environment: &str) -> bool {
    matches!(
        environment.trim().to_ascii_lowercase().as_str(),
        "production" | "prod"
    )
}

fn build_app_apply_plans(
    entries: Vec<Value>,
    tenant_id: &str,
    environment: &str,
) -> Result<Vec<AppApplyPlan>> {
    entries
        .into_iter()
        .map(|entry| {
            crate::manifest::validate::validate_cloud_app_cache_declarations(&entry)?;
            let entry = resolve_app_entry_for_environment(&entry, environment)?;
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("app entry is missing name"))?
                .to_string();
            let body = app_entry_to_api_body(&entry)?;
            let env_plan = plan_env_vars(&entry, environment)?;
            let sentry_plan = plan_sentry_integration(&entry)?;
            let has_resource_declarations = has_declarative_resource_declarations(&entry);
            let has_database_declarations = has_manifest_database_declarations(&entry);
            let has_cache_declaration = entry.get("cache").is_some();
            // Only the server-side ApplyManifest stores these, so that the
            // direct compute path would drop them without a word.
            let has_messaging_declaration =
                entry.get("messaging").is_some() || entry.get("subscriptions").is_some();
            let iac_manifest = if env_plan.secret_refs.is_empty()
                && env_plan.server_managed_credentials.is_empty()
                && env_plan.internal_service_refs.is_empty()
                && sentry_plan.is_none()
                && !has_resource_declarations
                && !has_database_declarations
                && !has_cache_declaration
                && !has_messaging_declaration
            {
                None
            } else {
                let mut manifest = cloud_app_manifest_for_iac(&entry, tenant_id)?;
                let requires_apply_target = sentry_plan
                    .as_ref()
                    .is_some_and(|plan| !plan.env_vars.is_empty());
                if requires_apply_target {
                    let target = apply_target_for_generated_env(environment)?;
                    manifest["spec"]["applyTarget"] = Value::String(target.to_string());
                } else if let Some(target) = apply_target_for_environment(environment) {
                    manifest["spec"]["applyTarget"] = Value::String(target.to_string());
                }
                Some(manifest)
            };
            let runner_backend = effective_build_runner_backend(&entry, environment)?;
            Ok(AppApplyPlan {
                name,
                body,
                env_plan,
                iac_manifest,
                sentry_plan,
                runner_backend,
            })
        })
        .collect()
}

/// Resolve one app entry before any plan or API write is constructed.
///
/// Runtime fields from the selected environment replace top-level app fields,
/// matching the typed IaC manifest behavior. Resource declarations retain their
/// environment scope, and the complete overlay map remains available to the
/// server-side reconciler. Env vars receive an explicit target so the
/// server-side materializer cannot fall back to a cross-target credential.
pub(crate) fn resolve_app_entry_for_environment(entry: &Value, environment: &str) -> Result<Value> {
    let environment = manifest_environment_key(environment.trim());
    if environment.is_empty() {
        return Err(anyhow!("--environment must not be empty"));
    }

    let mut resolved = entry.clone();
    let resolved_obj = resolved
        .as_object_mut()
        .ok_or_else(|| anyhow!("CloudApps app entry must be an object"))?;
    let selected_overlay = if let Some(environments) = resolved_obj.get("environments") {
        let environments = environments
            .as_object()
            .ok_or_else(|| anyhow!("app environments must be an object"))?;
        for (overlay_environment, overlay) in environments {
            let overlay = overlay.as_object().ok_or_else(|| {
                anyhow!(
                    "app environment overlay environments.{overlay_environment} must be an object"
                )
            })?;
            validate_environment_overlay_keys(overlay, overlay_environment)?;
        }
        let overlay = environments.get(environment).ok_or_else(|| {
            anyhow!(
                "app environment overlay environments.{environment} is not defined; refusing to apply the unresolved base entry"
            )
        })?;
        let overlay = overlay.as_object().ok_or_else(|| {
            anyhow!("app environment overlay environments.{environment} must be an object")
        })?;
        Some(overlay.clone())
    } else {
        None
    };
    if let Some(overlay) = selected_overlay {
        for (key, value) in &overlay {
            if is_environment_resource_declaration(key) {
                continue;
            }
            match resolved_obj.get_mut(key) {
                Some(base) => merge_overlay_value(base, value),
                None => {
                    resolved_obj.insert(key.clone(), value.clone());
                }
            }
        }
    }

    if let Some(env_vars) = resolved_obj.get_mut("envVars") {
        let env_vars = env_vars
            .as_array_mut()
            .ok_or_else(|| anyhow!("envVars must be an array"))?;
        for env_var in env_vars {
            let env_var = env_var
                .as_object_mut()
                .ok_or_else(|| anyhow!("env var entry must be an object"))?;
            if !env_var.contains_key("target") {
                let name = env_var
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("<unnamed>");
                let default_target = default_env_target(environment).with_context(|| {
                    format!(
                        "env var {name} in environment {environment} must define target explicitly"
                    )
                })?;
                env_var.insert(
                    "target".to_string(),
                    Value::String(default_target.to_string()),
                );
            }
        }
    }

    Ok(resolved)
}

fn validate_environment_overlay_keys(
    overlay: &serde_json::Map<String, Value>,
    environment: &str,
) -> Result<()> {
    for key in overlay.keys() {
        if !ENVIRONMENT_MATERIALIZATION_KEYS.contains(&key.as_str())
            && !is_environment_resource_declaration(key)
        {
            return Err(anyhow!(
                "app environment overlay environments.{environment} contains unsupported field {key}"
            ));
        }
    }
    Ok(())
}

/// Fields that describe the selected environment's build or runtime view.
/// These are materialized onto the top-level entry for REST and env planners.
const ENVIRONMENT_MATERIALIZATION_KEYS: &[&str] = &[
    "repository",
    "rootDirectory",
    "dockerContext",
    "framework",
    "deploymentTarget",
    "versionRetention",
    "scaling",
    "tier",
    "subnet",
    "build",
    "watchPaths",
    "pathsIgnore",
    "buildspecStrategy",
    "envVars",
    "integrations",
    "speedInsights",
    "rum",
    "middleware",
    "cache",
    "livenessProof",
    "readinessProof",
    "hooks",
];

/// Declarative resources whose lifecycle may span multiple environments.
/// They must retain their original environment scope for server reconciliation.
const ENVIRONMENT_RESOURCE_DECLARATION_KEYS: &[&str] = &[
    "worker",
    "kvNamespaces",
    "resources",
    "d1Databases",
    "provisionedDatabase",
    "r2Buckets",
    "customDomains",
];

fn is_environment_resource_declaration(key: &str) -> bool {
    ENVIRONMENT_RESOURCE_DECLARATION_KEYS.contains(&key)
}

/// Named-cluster managed databases (`databases`, PLT-3819) are a
/// tenant-scoped, base-level declaration reconciled by the server-side
/// ApplyManifest. They deliberately stay out of
/// `ENVIRONMENT_RESOURCE_DECLARATION_KEYS`: an overlay-level
/// `databases` must keep failing overlay validation instead of being
/// silently ignored by the server.
fn has_manifest_database_declarations(entry: &Value) -> bool {
    entry
        .get("databases")
        .and_then(Value::as_array)
        .is_some_and(|databases| !databases.is_empty())
}

fn has_declarative_resource_declarations(entry: &Value) -> bool {
    let Some(entry) = entry.as_object() else {
        return false;
    };
    if entry
        .keys()
        .any(|key| is_environment_resource_declaration(key))
    {
        return true;
    }
    entry
        .get("environments")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|environments| environments.values())
        .filter_map(Value::as_object)
        .any(|overlay| {
            overlay
                .keys()
                .any(|key| is_environment_resource_declaration(key))
        })
}

fn merge_overlay_value(base: &mut Value, overlay: &Value) {
    match (base.as_object_mut(), overlay.as_object()) {
        (Some(base), Some(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(key) {
                    Some(base_value) => merge_overlay_value(base_value, value),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        _ => *base = overlay.clone(),
    }
}

async fn preflight_build_runner_backends(api: &ApiClient, plans: &[AppApplyPlan]) -> Result<()> {
    if plans.is_empty() {
        return Ok(());
    }
    let availability: BuildRunnerBackendAvailabilityResponse =
        api.get("/v1/build-runner-backends").await?;
    validate_build_runner_backend_availability(plans, &availability)
}

fn validate_build_runner_backend_availability(
    plans: &[AppApplyPlan],
    availability: &BuildRunnerBackendAvailabilityResponse,
) -> Result<()> {
    for plan in plans {
        let selected = plan
            .runner_backend
            .as_deref()
            .or(availability.default_backend.as_deref());
        let Some(selected) = selected else {
            continue;
        };
        let available = availability
            .backends
            .iter()
            .find(|backend| backend.backend == selected)
            .is_some_and(|backend| backend.available);
        if !available {
            return Err(anyhow!(
                "build runner backend preflight failed for app {}: runnerBackend={} is selected but the control plane reports it is not available",
                plan.name,
                selected
            ));
        }
    }
    Ok(())
}

async fn preflight_internal_service_refs(
    api: &ApiClient,
    environment: &str,
    plans: &[AppApplyPlan],
) -> Result<()> {
    let refs = plans
        .iter()
        .flat_map(|plan| {
            plan.env_plan.internal_service_refs.iter().map(|reference| {
                InternalServiceRefsPreflightEntry {
                    app_name: plan.name.clone(),
                    env_var_name: reference.key.clone(),
                    internal_service_app: reference.app_name.clone(),
                    field: reference.field.clone(),
                }
            })
        })
        .collect::<Vec<_>>();
    if refs.is_empty() {
        return Ok(());
    }
    let response: InternalServiceRefsPreflightResponse = api
        .post(
            "/v1/internal-service-refs/preflight",
            &InternalServiceRefsPreflightRequest {
                environment: manifest_environment_key(environment).to_string(),
                pr_number: None,
                refs,
            },
        )
        .await?;
    let _checked = response.checked;
    Ok(())
}

fn effective_build_runner_backend(entry: &Value, environment: &str) -> Result<Option<String>> {
    let environment = manifest_environment_key(environment);
    let environment_backend = entry
        .get("environments")
        .and_then(Value::as_object)
        .and_then(|environments| environments.get(environment))
        .and_then(|overlay| overlay.get("build"))
        .and_then(|build| build.get("runnerBackend"))
        .and_then(Value::as_str);
    let default_backend = entry
        .get("build")
        .and_then(|build| build.get("runnerBackend"))
        .and_then(Value::as_str);
    environment_backend
        .or(default_backend)
        .map(parse_build_runner_backend)
        .transpose()
        .map(|backend| backend.map(ToString::to_string))
}

fn manifest_environment_key(environment: &str) -> &str {
    match environment.trim().to_ascii_lowercase().as_str() {
        "production" | "prod" => "production",
        "preview" => "preview",
        "staging" | "stage" => "staging",
        _ => environment,
    }
}

pub(crate) fn load_cloud_apps_manifest(path: &Path) -> Result<Value> {
    let content = std::fs::read_to_string(path)?;
    let mut apps = Vec::new();
    let mut oauth2_clients = HashMap::<(Option<String>, String), Value>::new();
    let mut non_app_kinds = Vec::new();

    for (index, doc) in serde_yaml::Deserializer::from_str(&content).enumerate() {
        let value = Value::deserialize(doc)
            .with_context(|| format!("parse YAML document {} in {}", index + 1, path.display()))?;
        if value.is_null() {
            continue;
        }
        match value.get("kind").and_then(Value::as_str) {
            Some("CloudApps") => apps.extend(cloud_apps_entries(&value)?),
            Some("CloudApp") => apps.push(cloud_app_entry(&value)?),
            Some("OAuth2Client") => {
                let dependency = oauth2_client_dependency(&value)?;
                let key = (dependency.tenant_id, dependency.name);
                if oauth2_clients
                    .insert(key.clone(), dependency.spec)
                    .is_some()
                {
                    return Err(anyhow!(
                        "manifest has multiple OAuth2Client documents named {}",
                        key.1
                    ));
                }
                non_app_kinds.push("OAuth2Client".to_string());
            }
            Some(kind) => non_app_kinds.push(kind.to_string()),
            None => non_app_kinds.push("<missing kind>".to_string()),
        }
    }

    if apps.is_empty() {
        return match non_app_kinds.first() {
            Some(kind) if kind == "<missing kind>" => Err(anyhow!("manifest is missing kind")),
            Some(kind) => Err(anyhow!("unsupported manifest kind: {kind}")),
            None => Err(anyhow!("manifest is empty")),
        };
    }
    enrich_oauth2_client_refs(&mut apps, &oauth2_clients)?;

    Ok(json!({
        "apiVersion": "apps.tachy.one/v1alpha",
        "kind": "CloudApps",
        "metadata": {
            "name": path
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("cloud-apps")
        },
        "spec": { "apps": apps }
    }))
}

fn cloud_apps_entries(value: &Value) -> Result<Vec<Value>> {
    let metadata = value.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let tenant_id = metadata.get("tenantId").cloned();
    let apps = value
        .get("spec")
        .and_then(|s| s.get("apps"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("CloudApps manifest must contain spec.apps[]"))?;

    let mut entries = Vec::new();
    for entry in apps {
        let mut entry = entry.clone();
        let entry_obj = entry
            .as_object_mut()
            .ok_or_else(|| anyhow!("CloudApps app entry must be an object"))?;
        entry_obj
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("CloudApps spec.apps[] entry is missing name"))?;
        if let Some(tenant_id) = tenant_id.clone() {
            entry_obj.insert(DOCUMENT_TENANT_ID_KEY.to_string(), tenant_id);
        }
        validate_cloud_app_entry_runner_backend(&entry)?;
        entries.push(entry);
    }
    Ok(entries)
}

fn cloud_app_entry(value: &Value) -> Result<Value> {
    let metadata = value.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let name = metadata
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("CloudApp manifest is missing metadata.name"))?;
    let mut entry = value.get("spec").cloned().unwrap_or_else(|| json!({}));
    let entry_obj = entry
        .as_object_mut()
        .ok_or_else(|| anyhow!("CloudApp spec must be an object"))?;
    entry_obj.insert("name".to_string(), Value::String(name.to_string()));
    if let Some(tenant_id) = metadata.get("tenantId").cloned() {
        entry_obj.insert(DOCUMENT_TENANT_ID_KEY.to_string(), tenant_id);
    }
    validate_cloud_app_entry_runner_backend(&entry)?;
    Ok(entry)
}

fn validate_cloud_app_entry_runner_backend(entry: &Value) -> Result<()> {
    let name = entry
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("<unnamed>");
    validate_build_runner_backend_at(
        entry.get("build"),
        &format!("app {name} build.runnerBackend"),
    )?;
    if let Some(environments) = entry.get("environments").and_then(Value::as_object) {
        for environment in ["preview", "staging", "production"] {
            let Some(overlay) = environments.get(environment) else {
                continue;
            };
            validate_build_runner_backend_at(
                overlay.get("build"),
                &format!("app {name} environments.{environment}.build.runnerBackend"),
            )?;
        }
    }
    Ok(())
}

fn validate_build_runner_backend_at(build: Option<&Value>, path: &str) -> Result<()> {
    let Some(build) = build else {
        return Ok(());
    };
    let Some(runner_backend) = build.get("runnerBackend") else {
        return Ok(());
    };
    let value = runner_backend
        .as_str()
        .ok_or_else(|| anyhow!("{path} must be a string"))?;
    parse_build_runner_backend(value).with_context(|| format!("invalid {path}"))?;
    Ok(())
}

fn parse_build_runner_backend(value: &str) -> Result<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "codebuild" | "aws_codebuild" | "aws-codebuild" => Ok("codebuild"),
        "github_actions" | "github-actions" => Ok("github_actions"),
        "kubernetes_kata" | "kubernetes-kata" | "k8s_kata" | "k8s-kata" | "hetzner_k3s_kata"
        | "hetzner-k3s-kata" => Ok("kubernetes_kata"),
        other => Err(anyhow!("unsupported build runner backend: {other}")),
    }
}

struct OAuth2ClientDependency {
    tenant_id: Option<String>,
    name: String,
    spec: Value,
}

fn oauth2_client_dependency(value: &Value) -> Result<OAuth2ClientDependency> {
    let metadata = value.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let name = metadata
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("OAuth2Client manifest is missing metadata.name"))?
        .to_string();
    let tenant_id = metadata
        .get("tenantId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let spec = value
        .get("spec")
        .cloned()
        .ok_or_else(|| anyhow!("OAuth2Client manifest {name} is missing spec"))?;
    if !spec.is_object() {
        return Err(anyhow!(
            "OAuth2Client manifest {name} spec must be an object"
        ));
    }
    Ok(OAuth2ClientDependency {
        tenant_id,
        name,
        spec,
    })
}

fn enrich_oauth2_client_refs(
    apps: &mut [Value],
    oauth2_clients: &HashMap<(Option<String>, String), Value>,
) -> Result<()> {
    if oauth2_clients.is_empty() {
        return Ok(());
    }

    for app in apps {
        let app_tenant_id = app
            .get(DOCUMENT_TENANT_ID_KEY)
            .and_then(Value::as_str)
            .map(ToString::to_string);
        if let Some(env_vars) = app.get_mut("envVars") {
            enrich_oauth2_client_refs_in_env_vars(
                env_vars,
                oauth2_clients,
                app_tenant_id.as_deref(),
            )?;
        }
        if let Some(environments) = app.get_mut("environments").and_then(Value::as_object_mut) {
            for overlay in environments.values_mut() {
                if let Some(env_vars) = overlay.get_mut("envVars") {
                    enrich_oauth2_client_refs_in_env_vars(
                        env_vars,
                        oauth2_clients,
                        app_tenant_id.as_deref(),
                    )?;
                }
            }
        }
    }

    Ok(())
}

fn enrich_oauth2_client_refs_in_env_vars(
    env_vars: &mut Value,
    oauth2_clients: &HashMap<(Option<String>, String), Value>,
    app_tenant_id: Option<&str>,
) -> Result<()> {
    let env_vars = env_vars
        .as_array_mut()
        .ok_or_else(|| anyhow!("envVars must be an array"))?;
    for env_var in env_vars {
        let Some(client_ref) = env_var
            .get_mut("valueFrom")
            .and_then(Value::as_object_mut)
            .and_then(|value_from| value_from.get_mut("oauth2ClientRef"))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        let Some(client_name) = client_ref.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(spec) = find_oauth2_client_dependency(oauth2_clients, app_tenant_id, client_name)?
        else {
            continue;
        };
        for key in [
            "clientType",
            "redirectUris",
            "allowedScopes",
            "grantTypes",
            "useTachyonUserPool",
        ] {
            if !client_ref.contains_key(key) {
                if let Some(value) = spec.get(key) {
                    client_ref.insert(key.to_string(), value.clone());
                }
            }
        }
    }

    Ok(())
}

fn find_oauth2_client_dependency<'a>(
    oauth2_clients: &'a HashMap<(Option<String>, String), Value>,
    tenant_id: Option<&str>,
    name: &str,
) -> Result<Option<&'a Value>> {
    let key = (tenant_id.map(ToString::to_string), name.to_string());
    if let Some(spec) = oauth2_clients.get(&key) {
        return Ok(Some(spec));
    }

    let matches = oauth2_clients
        .iter()
        .filter(|((_, client_name), _)| client_name == name)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Ok(None),
        [(_, spec)] => Ok(Some(*spec)),
        _ => Err(anyhow!(
            "OAuth2Client dependency {name} is ambiguous across manifest documents"
        )),
    }
}

pub(crate) fn normalize_cloud_apps_document(value: &Value) -> Result<Option<Value>> {
    let apps = match value.get("kind").and_then(Value::as_str) {
        Some("CloudApps") => cloud_apps_entries(value)?,
        Some("CloudApp") => vec![cloud_app_entry(value)?],
        _ => return Ok(None),
    };
    let name = value
        .get("metadata")
        .and_then(|metadata| metadata.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("cloud-apps");
    Ok(Some(json!({
        "apiVersion": "apps.tachy.one/v1alpha",
        "kind": "CloudApps",
        "metadata": {
            "name": name,
        },
        "spec": { "apps": apps }
    })))
}

pub(crate) fn select_app_entries(manifest: &Value, app: Option<&str>) -> Result<Vec<Value>> {
    let apps = manifest
        .get("spec")
        .and_then(|s| s.get("apps"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("CloudApps manifest must contain spec.apps[]"))?;
    let entries = apps
        .iter()
        .filter(|entry| {
            app.is_none_or(|name| entry.get("name").and_then(Value::as_str) == Some(name))
        })
        .cloned()
        .collect::<Vec<_>>();
    if entries.is_empty() {
        return Err(anyhow!(
            "no app entry matched {}",
            app.unwrap_or("<all apps>")
        ));
    }
    ensure_unique_app_names(&entries, app)?;
    Ok(entries)
}

fn ensure_unique_app_names(entries: &[Value], selected_app: Option<&str>) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    for entry in entries {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(name.to_string()) {
            duplicates.insert(name.to_string());
        }
    }
    if duplicates.is_empty() {
        return Ok(());
    }
    if let Some(app) = selected_app {
        return Err(anyhow!(
            "multiple CloudApps documents contain app {app}; app names must be unique to avoid ambiguous apply"
        ));
    }
    Err(anyhow!(
        "CloudApps manifest contains duplicate app name(s): {}",
        duplicates.into_iter().collect::<Vec<_>>().join(", ")
    ))
}

fn select_exactly_one_app_entry(
    manifest: &Value,
    app: Option<&str>,
    operation: &str,
) -> Result<Value> {
    let apps = manifest
        .get("spec")
        .and_then(|s| s.get("apps"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("CloudApps manifest must contain spec.apps[]"))?;
    if app.is_none() && apps.len() != 1 {
        return Err(anyhow!(
            "{operation} requires --app when the CloudApps manifest contains {} apps",
            apps.len()
        ));
    }
    let entries = select_app_entries(manifest, app)?;
    match entries.as_slice() {
        [entry] => Ok(entry.clone()),
        _ => Err(anyhow!(
            "{operation} requires exactly one selected app; pass --app to disambiguate"
        )),
    }
}

pub(super) fn select_single_app_entry(manifest: &Value, app: Option<&str>) -> Result<Value> {
    select_exactly_one_app_entry(manifest, app, "sync-secrets")
}

pub(crate) fn app_entry_to_api_body(entry: &Value) -> Result<Value> {
    let name = entry
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("app entry is missing name"))?;
    let repo = entry
        .get("repository")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("app entry {name} is missing repository"))?;
    let repo_str = |key: &str| -> Result<String> {
        repo.get(key)
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| anyhow!("app entry {name} repository.{key} is required"))
    };
    let framework = entry
        .get("framework")
        .and_then(Value::as_str)
        .unwrap_or("next_js");
    let deployment_target = entry
        .get("deploymentTarget")
        .and_then(Value::as_str)
        .unwrap_or("cloud_run");
    let build = entry.get("build").and_then(Value::as_object);
    let build_command = build.and_then(|b| {
        b.get("command")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .or_else(|| cargo_lambda_build_command(framework, b))
    });
    let mut body = json!({
        "name": name,
        "repository_url": repo_str("url")?,
        "repository_owner": repo_str("owner")?,
        "repository_name": repo_str("name")?,
        "default_branch": repo.get("defaultBranch").and_then(Value::as_str).unwrap_or("main"),
        "framework": framework,
        "deployment_target": deployment_target,
    });
    let obj = body.as_object_mut().unwrap();
    copy_string_field(entry, obj, "rootDirectory", "root_directory");
    copy_string_field(entry, obj, "dockerContext", "docker_context");
    copy_string_field(entry, obj, "buildspecStrategy", "buildspec_strategy");
    // `tier: enterprise` and its `subnet` choose the app's network profile,
    // which is what gives a Lambda app a route to PrivateLink-only resources.
    // The manifest schema has always parsed them, but they never reached the
    // API, so an enterprise app created from a manifest came back standard
    // and off-network.
    copy_string_field(entry, obj, "tier", "tier");
    copy_string_field(entry, obj, "subnet", "subnet");
    // Same shape of gap as tier/subnet above: `spec.scaling` was parsed and
    // then went nowhere, so an app declaring 2048 MiB kept being deployed at
    // the framework default. The app is the only durable home for these -- a
    // deployment's own scaling config is rebuilt empty on every deploy.
    if let Some(scaling) = entry.get("scaling").and_then(Value::as_object) {
        copy_i64_field_from_map(scaling, obj, "lambdaMemorySize", "lambda_memory_size");
        copy_i64_field_from_map(scaling, obj, "lambdaTimeout", "lambda_timeout");
    }
    if let Some(command) = build_command {
        obj.insert("build_command".to_string(), Value::String(command));
    }
    if let Some(build) = build {
        copy_string_field_from_map(build, obj, "installCommand", "install_command");
        copy_string_field_from_map(build, obj, "outputDirectory", "output_directory");
        copy_string_field_from_map(build, obj, "nodeVersion", "node_version");
    }
    if let Some(paths) = entry.get("watchPaths").and_then(Value::as_array) {
        let paths: Vec<Value> = paths
            .iter()
            .filter_map(|p| p.as_str().map(|s| Value::String(s.to_string())))
            .collect();
        obj.insert("watch_paths".to_string(), Value::Array(paths));
    }
    if let Some(paths) = entry.get("pathsIgnore").and_then(Value::as_array) {
        let paths: Vec<Value> = paths
            .iter()
            .filter_map(|p| p.as_str().map(|s| Value::String(s.to_string())))
            .collect();
        obj.insert("paths_ignore".to_string(), Value::Array(paths));
    }
    Ok(body)
}

fn copy_string_field(
    source: &Value,
    target: &mut serde_json::Map<String, Value>,
    from: &str,
    to: &str,
) {
    if let Some(value) = source.get(from).and_then(Value::as_str) {
        target.insert(to.to_string(), Value::String(value.to_string()));
    }
}

fn copy_string_field_from_map(
    source: &serde_json::Map<String, Value>,
    target: &mut serde_json::Map<String, Value>,
    from: &str,
    to: &str,
) {
    if let Some(value) = source.get(from).and_then(Value::as_str) {
        target.insert(to.to_string(), Value::String(value.to_string()));
    }
}

/// Copies an integer field, which the sizing knobs need and the string
/// helpers above cannot carry.
fn copy_i64_field_from_map(
    source: &serde_json::Map<String, Value>,
    target: &mut serde_json::Map<String, Value>,
    from: &str,
    to: &str,
) {
    if let Some(value) = source.get(from).and_then(Value::as_i64) {
        target.insert(to.to_string(), Value::from(value));
    }
}

fn cargo_lambda_build_command(
    framework: &str,
    build: &serde_json::Map<String, Value>,
) -> Option<String> {
    if framework != "cargo_lambda" {
        return None;
    }
    let package = build.get("package").and_then(Value::as_str)?;
    let binary = build.get("binary").and_then(Value::as_str);
    let release = build
        .get("release")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let arch = build.get("arch").and_then(Value::as_str).unwrap_or("arm64");
    let mut command = format!("cargo lambda build --package {package}");
    if let Some(binary) = binary {
        command.push_str(&format!(" --bin {binary}"));
    }
    if release {
        command.push_str(" --release");
    }
    if arch == "arm64" {
        command.push_str(" --arm64");
    }
    Some(command)
}

fn classify_app_action(existing: Option<&AppResponse>, body: &Value) -> (ApplyAction, Vec<String>) {
    match existing {
        None => (ApplyAction::Create, manifest_body_fields(body)),
        Some(app) => {
            let fields = manifest_body_fields(body)
                .into_iter()
                .filter(|field| app_field_value(app, field) != body[field])
                .collect::<Vec<_>>();
            let action = if fields.is_empty() {
                ApplyAction::NoChange
            } else {
                ApplyAction::Update
            };
            (action, fields)
        }
    }
}

fn app_api_body_with_clears(existing: Option<&AppResponse>, body: &Value) -> Value {
    let Some(existing) = existing else {
        return body.clone();
    };
    let mut body = body.clone();
    let Some(fields) = body.as_object_mut() else {
        return body;
    };
    for field in [
        "root_directory",
        "docker_context",
        "build_command",
        "install_command",
        "output_directory",
        "node_version",
    ] {
        if !fields.contains_key(field) && !app_field_value(existing, field).is_null() {
            fields.insert(field.to_string(), Value::String(String::new()));
        }
    }
    for field in ["watch_paths", "paths_ignore"] {
        if !fields.contains_key(field) && !app_field_value(existing, field).is_null() {
            fields.insert(field.to_string(), Value::Array(Vec::new()));
        }
    }
    if !fields.contains_key("buildspec_strategy")
        && app_field_value(existing, "buildspec_strategy") != json!("inline")
    {
        fields.insert("buildspec_strategy".to_string(), json!("inline"));
    }
    body
}

fn manifest_body_fields(body: &Value) -> Vec<String> {
    body.as_object()
        .map(|obj| obj.keys().cloned().collect())
        .unwrap_or_default()
}

fn app_field_value(app: &AppResponse, field: &str) -> Value {
    match field {
        "name" => json!(app.name),
        "repository_url" => opt_string_value(app.repository_url.as_deref()),
        "repository_owner" => opt_string_value(app.repository_owner.as_deref()),
        "repository_name" => opt_string_value(app.repository_name.as_deref()),
        "default_branch" => opt_string_value(app.default_branch.as_deref()),
        "framework" => opt_string_value(app.framework.as_deref()),
        "deployment_target" => opt_string_value(app.deployment_target.as_deref()),
        "connection_id" => opt_string_value(app.connection_id.as_deref()),
        "root_directory" => opt_string_value(app.root_directory.as_deref()),
        "docker_context" => opt_string_value(app.docker_context.as_deref()),
        "build_command" => opt_string_value(app.build_command.as_deref()),
        "install_command" => opt_string_value(app.install_command.as_deref()),
        "output_directory" => opt_string_value(app.output_directory.as_deref()),
        "node_version" => opt_string_value(app.node_version.as_deref()),
        "buildspec_strategy" => {
            opt_string_value(app.buildspec_strategy.as_deref().or(Some("inline")))
        }
        // The API defaults an unset tier to `standard`, so compare against
        // that rather than null; otherwise a manifest that says `standard`
        // would show up as a change on every apply.
        "tier" => opt_string_value(app.tier.as_deref().or(Some("standard"))),
        "subnet" => opt_string_value(app.subnet.as_deref()),
        "lambda_memory_size" => opt_i64_value(app.lambda_memory_size),
        "lambda_timeout" => opt_i64_value(app.lambda_timeout),
        "watch_paths" => match &app.watch_paths {
            Some(paths) if !paths.is_empty() => {
                Value::Array(paths.iter().map(|p| Value::String(p.clone())).collect())
            }
            _ => Value::Null,
        },
        "paths_ignore" => match &app.paths_ignore {
            Some(paths) if !paths.is_empty() => {
                Value::Array(paths.iter().map(|p| Value::String(p.clone())).collect())
            }
            _ => Value::Null,
        },
        _ => Value::Null,
    }
}

fn opt_i64_value(value: Option<i64>) -> Value {
    match value {
        Some(value) => Value::from(value),
        None => Value::Null,
    }
}

fn opt_string_value(value: Option<&str>) -> Value {
    match value.filter(|v| !v.is_empty()) {
        Some(value) => Value::String(value.to_string()),
        None => Value::Null,
    }
}

pub(crate) fn plan_env_vars(entry: &Value, environment: &str) -> Result<EnvPlan> {
    let mut plan = EnvPlan::default();

    if let Some(env_vars) = entry.get("envVars") {
        let env_vars = env_vars
            .as_array()
            .ok_or_else(|| anyhow!("envVars must be an array"))?;
        for env in env_vars {
            let key = env
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("env var entry is missing name"))?;
            let target = env
                .get("target")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .map(Ok)
                .unwrap_or_else(|| default_env_target(environment).map(ToString::to_string))?;
            let env_type = env.get("type").and_then(Value::as_str).unwrap_or("plain");
            let value = env.get("value").and_then(Value::as_str);
            let value_from = env.get("valueFrom");
            // A deployment reference is a plain value the server resolves at
            // build time (preview builds get the preview URL). It is stored in
            // the same `$compute_deployment_ref:<app>:<field>` form the IaC
            // apply writes, and like there the reference wins over a literal.
            if env_type != "credential" {
                if let Some(reference) = value_from
                    .map(compute_deployment_ref)
                    .transpose()?
                    .flatten()
                {
                    plan.plain.push(SetEnvVarEntry {
                        key: key.to_string(),
                        value: reference,
                        target: Some(target),
                        branch: None,
                        is_secret: Some(false),
                    });
                    continue;
                }
            }
            if env_type == "credential" || value_from.is_some() {
                if value.is_some() {
                    return Err(anyhow!("credential env var {key} must use valueFrom; literal values are not allowed"));
                }
                let value_from = value_from
                    .ok_or_else(|| anyhow!("credential env var {key} is missing valueFrom"))?;
                if extract_secret_ref(value_from)?.is_some() {
                    plan.secret_refs.push(SecretEnvRef {
                        key: key.to_string(),
                        target,
                    });
                    continue;
                }
                if let Some(source) = server_managed_credential_source(value_from) {
                    plan.server_managed_credentials
                        .push(ServerManagedCredentialRef {
                            key: key.to_string(),
                            target,
                            source,
                        });
                    continue;
                }
                if let Some((app_name, field)) = internal_service_ref(value_from)? {
                    plan.internal_service_refs.push(InternalServiceRefPlan {
                        key: key.to_string(),
                        app_name,
                        field,
                    });
                    continue;
                }
                return Err(anyhow!(
                    "credential env var {key} supports valueFrom.secret, valueFrom.databaseRef, valueFrom.oauth2ClientRef, valueFrom.storageRef, or valueFrom.internalService"
                ));
            } else {
                plan.plain.push(SetEnvVarEntry {
                    key: key.to_string(),
                    value: value
                        .ok_or_else(|| anyhow!("plain env var {key} must define value"))?
                        .to_string(),
                    target: Some(target),
                    branch: None,
                    is_secret: Some(false),
                });
            }
        }
    }

    if let Some(sentry) = plan_sentry_integration(entry)? {
        plan.sentry_integrations.push(sentry);
    }

    Ok(plan)
}

fn plan_sentry_integration(entry: &Value) -> Result<Option<SentryIntegrationPlan>> {
    let Some(project) = entry
        .get("integrations")
        .and_then(|integrations| integrations.get("sentry"))
        .and_then(|sentry| sentry.get("project"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|project| !project.is_empty())
    else {
        return Ok(None);
    };

    let explicit_env_vars = entry
        .get("envVars")
        .map(|env_vars| {
            env_vars
                .as_array()
                .ok_or_else(|| anyhow!("envVars must be an array"))
        })
        .transpose()?
        .into_iter()
        .flatten()
        .filter_map(|env| env.get("name").and_then(Value::as_str))
        .collect::<BTreeSet<_>>();

    let env_vars = ["NEXT_PUBLIC_SENTRY_DSN", "SENTRY_DSN"]
        .into_iter()
        .filter(|name| !explicit_env_vars.contains(*name))
        .map(ToString::to_string)
        .collect::<Vec<_>>();

    Ok(Some(SentryIntegrationPlan {
        project: project.to_string(),
        provider: sentry_provider_name(project),
        env_vars,
    }))
}

pub(super) fn sentry_provider_name(project: &str) -> String {
    let normalized = project
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string();
    format!("sentry_{normalized}")
}

async fn validate_sentry_integration(api: &ApiClient) -> Result<()> {
    let integrations: ListIntegrationsResponse = api.get("/v1/integrations").await?;
    let Some(sentry) = integrations
        .integrations
        .iter()
        .find(|integration| integration.provider.eq_ignore_ascii_case("sentry"))
    else {
        return Err(anyhow!(
            "Sentry integration is not available for this tenant. Enable the Sentry integration before running tachyon compute apps apply."
        ));
    };
    if !sentry.is_enabled {
        return Err(anyhow!(
            "Sentry integration is disabled for this tenant. Enable it before running tachyon compute apps apply."
        ));
    }
    if sentry.requires_setup {
        return Err(anyhow!(
            "Sentry integration requires setup. Configure the Sentry integration provider secrets before running tachyon compute apps apply."
        ));
    }

    let connections: ListConnectionsResponse = api.get("/v1/integrations/connections").await?;
    let active_connection = connections.connections.iter().any(|connection| {
        connection.provider.eq_ignore_ascii_case("sentry")
            && connection.status.eq_ignore_ascii_case("active")
    });
    if !active_connection {
        return Err(anyhow!(
            "Sentry integration is enabled but has no active connection for this tenant. Run tachyon iac integrations get sentry and connect Sentry first."
        ));
    }

    Ok(())
}

fn default_env_target(environment: &str) -> Result<&'static str> {
    match environment.trim().to_ascii_lowercase().as_str() {
        "production" | "prod" => Ok("production"),
        "preview" => Ok("preview"),
        "staging" | "stage" => Err(anyhow!(
            "environment {environment} has no safe implicit env var target"
        )),
        _ => Ok("all"),
    }
}

fn apply_target_for_environment(environment: &str) -> Option<&'static str> {
    match environment.trim().to_ascii_lowercase().as_str() {
        "production" | "prod" => Some("production"),
        "preview" => Some("preview"),
        _ => None,
    }
}

fn apply_target_for_generated_env(environment: &str) -> Result<&'static str> {
    apply_target_for_environment(environment).ok_or_else(|| {
        anyhow!("environment {environment} has no safe target for generated Sentry env vars")
    })
}

pub(crate) fn validate_generated_env_target(entry: &Value, environment: &str) -> Result<()> {
    let generates_sentry_env =
        plan_sentry_integration(entry)?.is_some_and(|plan| !plan.env_vars.is_empty());
    if generates_sentry_env {
        let _ = apply_target_for_generated_env(environment)?;
    }
    Ok(())
}

fn extract_secret_ref(value_from: &Value) -> Result<Option<String>> {
    let Some(secret) = value_from.get("secret") else {
        return Ok(None);
    };
    let (path, field) = if let Some(path) = secret.as_str() {
        (path, None)
    } else if let Some(path) = secret.get("path").and_then(Value::as_str) {
        let field = match secret.get("field") {
            None | Some(Value::Null) => None,
            Some(field) => Some(
                field
                    .as_str()
                    .ok_or_else(|| anyhow!("valueFrom.secret.field must be a string"))?
                    .trim(),
            ),
        };
        (path, field)
    } else {
        return Err(anyhow!(
            "valueFrom.secret must be a key string or object with path"
        ));
    };

    let reference = path.trim();
    let parts = reference.split('/').collect::<Vec<_>>();
    if parts.iter().any(|part| part.is_empty()) || parts[0].starts_with("tn_") {
        return Err(anyhow!(
            "valueFrom.secret path must not be empty, contain empty segments, or use tenant prefixes"
        ));
    }
    if field.is_none() && parts.len() != 2 {
        return Err(anyhow!(
            "valueFrom.secret object field is required for paths other than '<vault>/<key>'"
        ));
    }
    if let Some(field) = field {
        if field.is_empty() || field.contains('#') {
            return Err(anyhow!(
                "valueFrom.secret.field must not be empty or contain '#'"
            ));
        }
    }

    Ok(Some(reference.to_string()))
}

fn server_managed_credential_source(value_from: &Value) -> Option<ServerManagedCredentialSource> {
    if value_from.get("databaseRef").is_some() {
        return Some(ServerManagedCredentialSource::Database);
    }
    if value_from.get("oauth2ClientRef").is_some() {
        return Some(ServerManagedCredentialSource::OAuth2Client);
    }
    if value_from.get("storageRef").is_some() {
        return Some(ServerManagedCredentialSource::Storage);
    }
    None
}

fn compute_deployment_ref(value_from: &Value) -> Result<Option<String>> {
    let Some(reference) = value_from.get("computeDeploymentRef") else {
        return Ok(None);
    };
    let required = |name: &str| {
        reference
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("valueFrom.computeDeploymentRef.{name} is required"))
    };
    Ok(Some(format!(
        "$compute_deployment_ref:{}:{}",
        required("appName")?,
        required("field")?
    )))
}

fn internal_service_ref(value_from: &Value) -> Result<Option<(String, Option<String>)>> {
    let Some(reference) = value_from.get("internalService") else {
        return Ok(None);
    };
    let app_name = reference
        .get("appName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("valueFrom.internalService.appName is required"))?;
    let field = reference
        .get("field")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    Ok(Some((app_name.to_string(), field)))
}

pub(super) fn cloud_app_manifest_for_iac(entry: &Value, tenant_id: &str) -> Result<Value> {
    let name = entry
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("app entry is missing name"))?;
    let mut spec = entry.clone();
    spec.as_object_mut()
        .ok_or_else(|| anyhow!("CloudApps app entry must be an object"))?
        .remove("name");
    spec.as_object_mut()
        .ok_or_else(|| anyhow!("CloudApps app entry must be an object"))?
        .remove(DOCUMENT_TENANT_ID_KEY);
    Ok(json!({
        "apiVersion": "apps.tachy.one/v1alpha",
        "kind": "CloudApp",
        "metadata": {
            "tenantId": tenant_id,
            "name": name,
        },
        "spec": spec,
    }))
}

/// Header carrying the change-control approval token to the server-side
/// gate (ADR 0011 Layer 1). Sent as a header, not a GraphQL input field,
/// so the token never lands in request-body logs.
const CHANGE_CONTROL_TOKEN_HEADER: &str = "x-tachyon-change-control-token";

async fn graphql_request_with_change_control(
    api: &ApiClient,
    body: Value,
    change_control_token: Option<&str>,
) -> Result<Value> {
    let url = format!("{}/v1/graphql", api.base_url);
    let mut request = api.authorize(api.client.post(url).json(&body)).await;
    if let Some(token) = change_control_token
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        request = request.header(CHANGE_CONTROL_TOKEN_HEADER, token);
    }
    let response = request.send().await?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await?;
        return Err(anyhow!(
            "graphql request failed: status={status}, body={body}"
        ));
    }
    let payload: Value = response.json().await?;
    if let Some(errors) = payload.get("errors") {
        return Err(anyhow!("graphql error: {errors}"));
    }
    payload
        .get("data")
        .cloned()
        .ok_or_else(|| anyhow!("missing data in graphql response"))
}

async fn save_compute_cloud_app_manifest(
    api: &ApiClient,
    manifest: &Value,
    change_control_token: Option<&str>,
) -> Result<()> {
    let tenant_id = manifest
        .get("metadata")
        .and_then(|metadata| metadata.get("tenantId"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("CloudApp manifest is missing metadata.tenantId"))?;
    let body = json!({
        "query": r#"
          mutation SaveManifest($input: SaveManifestInput!) {
            saveManifest(input: $input) { kind }
          }
        "#,
        "variables": {
            "input": {
                "tenantId": tenant_id,
                "manifest": serde_json::to_string(manifest)?,
            }
        }
    });
    graphql_request_with_change_control(api, body, change_control_token).await?;
    Ok(())
}

async fn apply_compute_cloud_app_manifest(
    api: &ApiClient,
    manifest: &Value,
    release_checks_only: bool,
    change_control_token: Option<&str>,
) -> Result<Vec<String>> {
    if !release_checks_only {
        save_compute_cloud_app_manifest(api, manifest, change_control_token).await?;
    }
    let name = manifest
        .get("metadata")
        .and_then(|metadata| metadata.get("name"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("CloudApp manifest is missing metadata.name"))?;
    let mut apply_input = json!({
        "kind": "CloudApp",
        "name": name,
        "dryRun": false,
    });
    if release_checks_only {
        apply_input["releaseChecksOnly"] = Value::Bool(true);
        apply_input["releaseChecksManifest"] = Value::String(serde_json::to_string(manifest)?);
    }
    let request = |selection: &str| {
        json!({
            "query": format!(
                "mutation ApplyManifest($input: ApplyManifestInput!) {{ \
                 applyManifest(input: $input) {{ {selection} }} }}"
            ),
            "variables": { "input": apply_input }
        })
    };
    let data = match graphql_request_with_change_control(
        api,
        request("success notices"),
        change_control_token,
    )
    .await
    {
        // An older tachyon-api rejects the query before it applies anything.
        Err(error) if is_unknown_field_error(&error.to_string(), "notices") => {
            graphql_request_with_change_control(api, request("success"), change_control_token)
                .await?
        }
        result => result?,
    };
    ensure_apply_manifest_succeeded(&data)?;
    Ok(notice_lines(&data["applyManifest"]))
}

fn ensure_apply_manifest_succeeded(data: &Value) -> Result<()> {
    let success = data
        .get("applyManifest")
        .and_then(|result| result.get("success"))
        .and_then(Value::as_bool);
    if success != Some(true) {
        return Err(anyhow!("CloudApp applyManifest did not report success"));
    }
    Ok(())
}

pub(crate) async fn run_apps_sync_secrets(
    api: &ApiClient,
    file: &Path,
    selected_app: Option<&str>,
    environment: &str,
    dry_run: bool,
) -> Result<()> {
    if environment.trim().is_empty() {
        return Err(anyhow!("--environment must not be empty"));
    }

    let manifest = load_cloud_apps_manifest(file)?;
    let entry = select_single_app_entry(&manifest, selected_app)?;
    let entry = resolve_app_entry_for_environment(&entry, environment)?;
    let app_name = entry
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("app entry is missing name"))?;
    let request = build_sync_secrets_request(&entry, environment)?;

    println!("Manifest:    {}", file.display());
    println!("App:         {app_name}");
    println!("Environment: {environment}");
    println!("Mode:        {}", if dry_run { "dry-run" } else { "sync" });

    if request.refs.is_empty() {
        println!("Secret refs: <none>");
        println!("No secret references found; nothing to sync.");
        return Ok(());
    }

    println!(
        "Secret refs: {}",
        render_sync_secret_refs(&request.refs).join(", ")
    );
    if dry_run {
        println!("No API request sent.");
        return Ok(());
    }

    let live: ListAppsResponse = api.get("/v1/compute/apps").await?;
    let app = live
        .apps
        .iter()
        .find(|app| app.name == app_name)
        .ok_or_else(|| {
            anyhow!(
                "Cloud App {app_name} was not found in the current tenant; run `tachyon compute apps apply` first"
            )
        })?;
    // Server dependency: Cloud Apps API owns SSoT reads and platform writes for
    // this endpoint. The CLI sends only manifest refs; it never resolves values.
    let response: SyncSecretsResponse = api
        .post(
            &format!("/v1/compute/apps/{}/secrets/sync", app.id),
            &request,
        )
        .await?;

    println!("Synced {} secret reference(s).", response.synced);
    if !response.skipped.is_empty() {
        println!("Skipped: {}", response.skipped.join(", "));
    }
    Ok(())
}

pub(super) fn build_sync_secrets_request(
    entry: &Value,
    environment: &str,
) -> Result<SyncSecretsRequest> {
    let app_name = entry
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("app entry is missing name"))?
        .to_string();
    let _ = plan_env_vars(entry, environment)?;
    let refs = collect_sync_secret_refs(entry, environment)?;
    Ok(SyncSecretsRequest {
        app_name,
        environment: environment.to_string(),
        manifest_kind: "CloudApp".to_string(),
        refs,
    })
}

fn collect_sync_secret_refs(entry: &Value, environment: &str) -> Result<Vec<SyncSecretRef>> {
    let Some(env_vars) = entry.get("envVars") else {
        return Ok(Vec::new());
    };
    let env_vars = env_vars
        .as_array()
        .ok_or_else(|| anyhow!("envVars must be an array"))?;
    let mut refs = Vec::new();
    for env in env_vars {
        let key = env
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("env var entry is missing name"))?;
        let target = env
            .get("target")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .map(Ok)
            .unwrap_or_else(|| default_env_target(environment).map(ToString::to_string))?;
        let Some(value_from) = env.get("valueFrom") else {
            continue;
        };
        if let Some(source_ref) = value_from.get("secret") {
            refs.push(SyncSecretRef {
                key: key.to_string(),
                target,
                source: "secretRef".to_string(),
                source_ref: source_ref.clone(),
            });
            continue;
        }
        for source in ["oauth2ClientRef", "databaseRef", "storageRef"] {
            if let Some(source_ref) = value_from.get(source) {
                refs.push(SyncSecretRef {
                    key: key.to_string(),
                    target,
                    source: source.to_string(),
                    source_ref: source_ref.clone(),
                });
                break;
            }
        }
    }
    refs.sort_by(|a, b| {
        a.key
            .cmp(&b.key)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.source.cmp(&b.source))
    });
    Ok(refs)
}

pub(super) fn render_sync_secret_refs(refs: &[SyncSecretRef]) -> Vec<String> {
    refs.iter()
        .map(|reference| {
            format!(
                "{}({}; {})",
                reference.key, reference.target, reference.source
            )
        })
        .collect()
}

async fn apply_env_plan(
    api: &ApiClient,
    app_id: &str,
    plan: &EnvPlan,
    dry_run: bool,
) -> Result<(Vec<String>, Vec<String>)> {
    let changed = plan
        .plain
        .iter()
        .map(|entry| {
            format!(
                "{}({})",
                entry.key,
                entry.target.as_deref().unwrap_or("all")
            )
        })
        .collect::<Vec<_>>();
    if !plan.plain.is_empty() && !dry_run && app_id != "<new app>" {
        let req = SetEnvVarsRequest {
            env_vars: plan.plain.clone(),
        };
        let _: ListEnvVarsResponse = api
            .put(&format!("/v1/compute/apps/{app_id}/env"), &req)
            .await?;
    }

    let missing = if !plan.secret_refs.is_empty() && !dry_run && app_id != "<new app>" {
        find_missing_secret_refs(api, app_id, &plan.secret_refs).await?
    } else {
        plan.secret_refs
            .iter()
            .map(|secret| format!("{}({})", secret.key, secret.target))
            .collect()
    };
    Ok((changed, missing))
}

async fn find_missing_secret_refs(
    api: &ApiClient,
    app_id: &str,
    secret_refs: &[SecretEnvRef],
) -> Result<Vec<String>> {
    if secret_refs.is_empty() || app_id == "<new app>" {
        return Ok(Vec::new());
    }
    let resp: ListEnvVarsResponse = api.get(&format!("/v1/compute/apps/{app_id}/env")).await?;
    let current = resp
        .env_vars
        .into_iter()
        .filter(|var| var.is_secret.unwrap_or(false))
        .map(|var| (var.key, var.target.unwrap_or_else(|| "all".to_string())))
        .collect::<BTreeSet<_>>();
    Ok(missing_secret_refs(&current, secret_refs))
}

fn missing_secret_refs(
    current: &BTreeSet<(String, String)>,
    secret_refs: &[SecretEnvRef],
) -> Vec<String> {
    secret_refs
        .iter()
        .filter(|secret| !current.contains(&(secret.key.clone(), secret.target.clone())))
        .map(|secret| format!("{}({})", secret.key, secret.target))
        .collect()
}

pub(super) fn run_apps_feedback(tenant_id: &str, app_id: &str, args: &FeedbackArgs) -> Result<()> {
    let payload = build_feedback_payload(tenant_id, app_id, args)?;
    if args.json {
        print_json(&payload)?;
    } else {
        println!("{}", render_feedback_markdown(&payload));
    }
    Ok(())
}

pub(super) fn build_feedback_payload(
    tenant_id: &str,
    app_id: &str,
    args: &FeedbackArgs,
) -> Result<FeedbackPayload> {
    let metadata = parse_feedback_metadata(&args.metadata)?;
    Ok(FeedbackPayload {
        app_id: app_id.to_string(),
        operator_id: tenant_id.to_string(),
        kind: args.kind,
        severity: args.severity,
        message: args.message.clone(),
        url: args.url.clone(),
        build_id: args.build_id.clone(),
        deployment_id: args.deployment_id.clone(),
        contact: args.contact.clone(),
        metadata,
        created_at: Utc::now().to_rfc3339(),
    })
}

pub(super) fn parse_feedback_metadata(entries: &[String]) -> Result<BTreeMap<String, String>> {
    let mut metadata = BTreeMap::new();
    for entry in entries {
        let (key, value) = entry
            .split_once('=')
            .ok_or_else(|| anyhow!("metadata must be KEY=VALUE, got `{entry}`"))?;
        let key = key.trim();
        if key.is_empty() {
            return Err(anyhow!("metadata key must not be empty"));
        }
        if is_secret_like_key(key) {
            return Err(anyhow!(
                "metadata key `{key}` looks secret-like; do not pass secret values to feedback"
            ));
        }
        metadata.insert(key.to_string(), value.trim().to_string());
    }
    Ok(metadata)
}

fn is_secret_like_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['-', '.'], "_");
    [
        "secret",
        "token",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "private_key",
        "credential",
        "authorization",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
}

pub(super) fn render_feedback_markdown(payload: &FeedbackPayload) -> String {
    let mut lines = vec![
        "# Cloud App Feedback".to_string(),
        String::new(),
        format!("- App ID: {}", payload.app_id),
        format!("- Operator ID: {}", payload.operator_id),
        format!("- Kind: {}", payload.kind),
        format!("- Severity: {}", payload.severity),
        format!("- Created At: {}", payload.created_at),
    ];

    if let Some(url) = &payload.url {
        lines.push(format!("- URL: {url}"));
    }
    if let Some(build_id) = &payload.build_id {
        lines.push(format!("- Build ID: {build_id}"));
    }
    if let Some(deployment_id) = &payload.deployment_id {
        lines.push(format!("- Deployment ID: {deployment_id}"));
    }
    if let Some(contact) = &payload.contact {
        lines.push(format!("- Contact: {contact}"));
    }
    if !payload.metadata.is_empty() {
        lines.push("- Metadata:".to_string());
        for (key, value) in &payload.metadata {
            lines.push(format!("  - {key}: {value}"));
        }
    }

    lines.extend([
        String::new(),
        "## Message".to_string(),
        String::new(),
        payload.message.clone(),
    ]);

    lines.join("\n")
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write_manifest(content: &str) -> (TempDir, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("tachyon.yml");
        fs::write(&path, content).unwrap();
        (tmp, path)
    }

    #[test]
    fn load_cloud_apps_manifest_reads_apps_from_all_yaml_documents() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
metadata:
  name: first
spec:
  apps:
    - name: api
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
---
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
metadata:
  name: second
spec:
  apps:
    - name: fieldadmin
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let first = select_app_entries(&manifest, Some("api")).unwrap();
        let second = select_app_entries(&manifest, Some("fieldadmin")).unwrap();

        assert_eq!(first[0]["name"], "api");
        assert_eq!(second[0]["name"], "fieldadmin");
    }

    #[test]
    fn load_cloud_apps_manifest_enriches_oauth2_client_refs_from_dependency_documents() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
metadata:
  name: first
  tenantId: tn_01hjjn348rn3t49zz6hvmfq67p
spec:
  apps:
    - name: fieldadmin
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
      framework: vinext
      deploymentTarget: cloudflare_pages
      envVars:
        - name: COGNITO_CLIENT_ID
          type: credential
          valueFrom:
            oauth2ClientRef:
              name: fieldadmin-web
              field: clientId
---
apiVersion: apps.tachy.one/v1alpha
kind: OAuth2Client
metadata:
  name: fieldadmin-web
  tenantId: tn_01hjjn348rn3t49zz6hvmfq67p
spec:
  clientType: public
  redirectUris:
    - https://fieldadmin.txcloud.app/api/auth/callback/cognito
  allowedScopes:
    - openid
    - profile
  grantTypes:
    - authorization_code
    - password
  useTachyonUserPool: true
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let entries = select_app_entries(&manifest, Some("fieldadmin")).unwrap();
        let client_ref = &entries[0]["envVars"][0]["valueFrom"]["oauth2ClientRef"];

        assert_eq!(
            client_ref["redirectUris"][0],
            "https://fieldadmin.txcloud.app/api/auth/callback/cognito"
        );
        assert_eq!(client_ref["allowedScopes"], json!(["openid", "profile"]));
        assert_eq!(client_ref["clientType"], "public");
        assert_eq!(
            client_ref["grantTypes"],
            json!(["authorization_code", "password"])
        );
        assert_eq!(client_ref["useTachyonUserPool"], true);

        let iac_manifest =
            cloud_app_manifest_for_iac(&entries[0], "tn_01hjjn348rn3t49zz6hvmfq67p").unwrap();
        let iac_ref = &iac_manifest["spec"]["envVars"][0]["valueFrom"]["oauth2ClientRef"];
        assert_eq!(iac_ref["allowedScopes"], json!(["openid", "profile"]));
        assert_eq!(iac_ref["clientType"], "public");
        assert!(iac_manifest["spec"].get(DOCUMENT_TENANT_ID_KEY).is_none());
    }

    #[test]
    fn load_cloud_apps_manifest_enriches_oauth2_client_refs_in_environment_overlays() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
metadata:
  name: first
  tenantId: tn_01hjjn348rn3t49zz6hvmfq67p
spec:
  apps:
    - name: fieldadmin
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
      environments:
        preview:
          envVars:
            - name: COGNITO_CLIENT_ID
              type: credential
              valueFrom:
                oauth2ClientRef:
                  name: fieldadmin-web
                  field: clientId
---
apiVersion: apps.tachy.one/v1alpha
kind: OAuth2Client
metadata:
  name: fieldadmin-web
  tenantId: tn_01hjjn348rn3t49zz6hvmfq67p
spec:
  clientType: public
  allowedScopes:
    - openid
    - profile
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let entries = select_app_entries(&manifest, Some("fieldadmin")).unwrap();
        let client_ref =
            &entries[0]["environments"]["preview"]["envVars"][0]["valueFrom"]["oauth2ClientRef"];

        assert_eq!(client_ref["clientType"], "public");
        assert_eq!(client_ref["allowedScopes"], json!(["openid", "profile"]));
    }

    #[test]
    fn load_cloud_apps_manifest_skips_unsupported_documents() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: iac.tachy.one/v1alpha
kind: TerraformStack
metadata:
  name: infra
---
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
spec:
  apps:
    - name: field
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let entries = select_app_entries(&manifest, Some("field")).unwrap();

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["name"], "field");
    }

    #[test]
    fn load_cloud_apps_manifest_accepts_allowed_runner_backend() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
spec:
  apps:
    - name: field
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
      build:
        runnerBackend: kubernetes_kata
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let entries = select_app_entries(&manifest, Some("field")).unwrap();
        let body = app_entry_to_api_body(&entries[0]).unwrap();

        assert_eq!(body["name"], "field");
    }

    /// The incident: a manifest declared 2048 MiB, `plan` said "changed:
    /// <none>", and the app kept deploying at the framework default because
    /// the value never made it into the REST body.
    #[test]
    fn api_body_carries_declared_lambda_sizing() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
spec:
  apps:
    - name: field
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
      deploymentTarget: lambda
      scaling:
        lambdaMemorySize: 2048
        lambdaTimeout: 60
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let entries = select_app_entries(&manifest, Some("field")).unwrap();
        let body = app_entry_to_api_body(&entries[0]).unwrap();

        assert_eq!(body["lambda_memory_size"], 2048);
        assert_eq!(body["lambda_timeout"], 60);
    }

    /// A manifest that says nothing about sizing must not send anything:
    /// omitting the field is how a caller says "leave it alone", and sending
    /// a default here would overwrite whatever the app already had.
    #[test]
    fn api_body_omits_lambda_sizing_when_not_declared() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
spec:
  apps:
    - name: field
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let entries = select_app_entries(&manifest, Some("field")).unwrap();
        let body = app_entry_to_api_body(&entries[0]).unwrap();

        assert!(body.get("lambda_memory_size").is_none());
        assert!(body.get("lambda_timeout").is_none());
    }

    fn app_with_sizing(memory: Option<i64>, timeout: Option<i64>) -> AppResponse {
        serde_json::from_value(json!({
            "id": "app_1",
            "name": "field",
            "lambda_memory_size": memory,
            "lambda_timeout": timeout,
        }))
        .unwrap()
    }

    /// Without reading the value back, a declaration never equals what the
    /// app has, so `plan` reports it as changed on every run and an apply is
    /// sent forever. It also means an operator cannot tell a declaration that
    /// took from one that was dropped -- which is how a 2048 MiB manifest sat
    /// next to a 512 MiB deployment unnoticed.
    #[test]
    fn declared_sizing_matching_the_app_is_not_a_change() {
        let app = app_with_sizing(Some(2048), Some(60));
        let body = json!({
            "name": "field",
            "lambda_memory_size": 2048,
            "lambda_timeout": 60,
        });

        let (action, changed) = classify_app_action(Some(&app), &body);

        assert!(matches!(action, ApplyAction::NoChange), "{changed:?}");
        assert!(changed.is_empty(), "{changed:?}");
    }

    #[test]
    fn a_different_declared_size_is_still_a_change() {
        let app = app_with_sizing(Some(512), None);
        let body = json!({"name": "field", "lambda_memory_size": 2048});

        let (action, changed) = classify_app_action(Some(&app), &body);

        assert!(matches!(action, ApplyAction::Update));
        assert_eq!(changed, vec!["lambda_memory_size".to_string()]);
    }

    #[test]
    fn api_body_carries_enterprise_network_profile() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
spec:
  apps:
    - name: field
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
      framework: cargo_lambda
      deploymentTarget: lambda
      tier: enterprise
      subnet: enterprise-field
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let entries = select_app_entries(&manifest, Some("field")).unwrap();
        let body = app_entry_to_api_body(&entries[0]).unwrap();

        // Without these the app is created on the standard tier with no
        // subnet, so a Lambda that needs PrivateLink egress silently lands
        // off-network.
        assert_eq!(body["tier"], "enterprise");
        assert_eq!(body["subnet"], "enterprise-field");
    }

    #[test]
    fn api_body_omits_network_profile_when_manifest_does() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
spec:
  apps:
    - name: field
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let entries = select_app_entries(&manifest, Some("field")).unwrap();
        let body = app_entry_to_api_body(&entries[0]).unwrap();

        assert!(body.get("tier").is_none());
        assert!(body.get("subnet").is_none());
    }

    /// A cargo_lambda app built on GitHub Actions can omit `build.command`;
    /// apply must accept the backend and derive the command from
    /// package/binary/release/arch, matching the server-side fallback.
    #[test]
    fn apply_plan_accepts_github_actions_cargo_lambda_without_command() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
spec:
  apps:
    - name: library-api
      repository:
        url: https://github.com/quantum-box/library
        owner: quantum-box
        name: library
      framework: cargo_lambda
      deploymentTarget: lambda
      build:
        runnerBackend: github_actions
        package: library-api
        binary: lambda-library-api
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let entries = select_app_entries(&manifest, Some("library-api")).unwrap();
        let plans =
            build_app_apply_plans(entries, "tn_01ks18jhh1xvggktfzjx5jqsen", "prod").unwrap();
        let plan = &plans[0];

        assert_eq!(plan.runner_backend.as_deref(), Some("github_actions"));
        assert_eq!(
            plan.body["build_command"],
            "cargo lambda build --package library-api --bin lambda-library-api --release --arm64"
        );
        assert!(plan.body.get("install_command").is_none());

        let availability = BuildRunnerBackendAvailabilityResponse {
            default_backend: Some("codebuild".to_string()),
            backends: vec![BuildRunnerBackendStatusResponse {
                backend: "github_actions".to_string(),
                available: true,
            }],
        };
        validate_build_runner_backend_availability(&plans, &availability).unwrap();
    }

    #[test]
    fn parse_build_runner_backend_matches_server_aliases() {
        for (input, expected) in [
            ("github_actions", "github_actions"),
            ("GitHub-Actions", "github_actions"),
            ("aws-codebuild", "codebuild"),
            ("hetzner_k3s_kata", "kubernetes_kata"),
        ] {
            assert_eq!(parse_build_runner_backend(input).unwrap(), expected);
        }
    }

    #[test]
    fn load_cloud_apps_manifest_rejects_unknown_runner_backend() {
        let (_tmp, path) = write_manifest(
            r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
spec:
  apps:
    - name: field
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
      environments:
        production:
          build:
            runnerBackend: local_shell
"#,
        );

        let error = load_cloud_apps_manifest(&path).unwrap_err().to_string();

        assert!(error.contains("invalid app field environments.production.build.runnerBackend"));
    }

    #[test]
    fn effective_build_runner_backend_prefers_environment_overlay() {
        let entry = json!({
            "name": "field",
            "build": {
                "runnerBackend": "codebuild",
                "package": "tachyon-field-api",
                "binary": "bootstrap"
            },
            "environments": {
                "production": {
                    "build": {
                        "runnerBackend": "kubernetes_kata"
                    }
                }
            }
        });

        let backend = effective_build_runner_backend(&entry, "prod").unwrap();

        assert_eq!(backend.as_deref(), Some("kubernetes_kata"));
    }

    #[test]
    fn apply_plan_resolves_preview_overlay_before_every_planner() {
        let entry = json!({
            "name": "tachyon-field-api",
            "repository": {
                "url": "https://github.com/quantum-box/tachyonfield",
                "owner": "quantum-box",
                "name": "tachyonfield",
                "defaultBranch": "main"
            },
            "framework": "cargo_lambda",
            "deploymentTarget": "lambda",
            "rootDirectory": "apps/api-production",
            "build": {
                "runnerBackend": "codebuild",
                "package": "tachyon-field-api",
                "binary": "bootstrap"
            },
            "envVars": [{
                "name": "DATABASE_URL",
                "type": "credential",
                "valueFrom": {
                    "databaseRef": {
                        "name": "tidb_field_prod",
                        "field": "url"
                    }
                }
            }],
            "environments": {
                "preview": {
                    "rootDirectory": "apps/api-preview",
                    "build": {
                        "runnerBackend": "kubernetes_kata"
                    },
                    "envVars": [{
                        "name": "DATABASE_URL",
                        "type": "credential",
                        "valueFrom": {
                            "secret": {
                                "path": "providers/tidb_field_preview",
                                "field": "DATABASE_URL"
                            }
                        }
                    }]
                }
            }
        });

        let plans =
            build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "preview").unwrap();
        let plan = &plans[0];

        assert_eq!(plan.runner_backend.as_deref(), Some("kubernetes_kata"));
        assert!(plan.body["build_command"].as_str().is_some_and(|command| {
            command.contains("--package tachyon-field-api") && command.contains("--bin bootstrap")
        }));
        assert!(plan.env_plan.server_managed_credentials.is_empty());
        assert_eq!(plan.env_plan.secret_refs.len(), 1);
        assert_eq!(plan.env_plan.secret_refs[0].key, "DATABASE_URL");
        assert_eq!(plan.env_plan.secret_refs[0].target, "preview");
        let manifest = plan.iac_manifest.as_ref().unwrap();
        assert_eq!(
            manifest["spec"]["environments"]["preview"]["envVars"][0]["valueFrom"]["secret"]
                ["path"],
            "providers/tidb_field_preview"
        );
        assert!(manifest["spec"]["envVars"][0]["valueFrom"]
            .get("databaseRef")
            .is_none());
        assert_eq!(
            manifest["spec"]["envVars"][0]["valueFrom"]["secret"]["path"],
            "providers/tidb_field_preview"
        );
        assert_eq!(
            manifest["spec"]["envVars"][0]["valueFrom"]["secret"]["field"],
            "DATABASE_URL"
        );
        assert_eq!(manifest["spec"]["envVars"][0]["target"], "preview");
        assert_eq!(plan.body["root_directory"], "apps/api-preview");
    }

    #[test]
    fn production_apply_preserves_preview_resource_declarations_for_iac() {
        let entry = json!({
            "name": "courseboard-api",
            "repository": {
                "url": "https://github.com/quantum-box/courseboard",
                "owner": "quantum-box",
                "name": "courseboard"
            },
            "rootDirectory": "apps/base",
            "environments": {
                "production": {
                    "rootDirectory": "apps/production"
                },
                "preview": {
                    "rootDirectory": "apps/preview",
                    "kvNamespaces": [{"binding": "SESSIONS"}],
                    "worker": {
                        "generateConfig": true,
                        "main": "src/index.ts",
                        "compatibilityDate": "2026-06-18",
                        "durableObjects": [{ "binding": "ROOMS", "className": "Room" }],
                        "migrations": [{ "tag": "v1", "newSqliteClasses": ["Room"] }]
                    },
                    "resources": [{
                        "type": "sentry",
                        "name": "courseboard-preview",
                        "config": { "organization": "quantum-box", "team": "platform" }
                    }],
                    "d1Databases": [{
                        "binding": "DB",
                        "databaseName": "courseboard-preview"
                    }],
                    "provisionedDatabase": {
                        "provider": "tidb",
                        "engine": "mysql",
                        "envVar": "DATABASE_URL"
                    },
                    "r2Buckets": [{
                        "binding": "ASSETS",
                        "bucketName": "courseboard-preview"
                    }],
                    "customDomains": [{
                        "hostname": "preview.courseboard.example"
                    }]
                }
            }
        });

        let plans =
            build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "production")
                .unwrap();
        let plan = &plans[0];
        let spec = &plan.iac_manifest.as_ref().unwrap()["spec"];

        assert_eq!(plan.body["root_directory"], "apps/production");
        assert_eq!(spec["rootDirectory"], "apps/production");
        assert_eq!(
            spec["environments"]["preview"]["rootDirectory"],
            "apps/preview"
        );
        for key in ENVIRONMENT_RESOURCE_DECLARATION_KEYS {
            assert!(
                spec["environments"]["preview"].get(key).is_some(),
                "preview resource declaration {key} was dropped"
            );
            assert!(
                spec.get(key).is_none(),
                "preview resource declaration {key} lost its environment scope"
            );
        }
        assert_eq!(spec["applyTarget"], "production");
    }

    #[test]
    fn worker_declaration_alone_triggers_iac_save_and_preserves_migrations() {
        let worker = json!({
            "generateConfig": true,
            "main": "src/index.ts",
            "compatibilityDate": "2026-06-18",
            "durableObjects": [{ "binding": "ROOMS", "className": "Room" }],
            "migrations": [{ "tag": "v1", "newSqliteClasses": ["Room"] }]
        });
        let entry = json!({
            "name": "order-sync",
            "repository": {
                "url": "https://github.com/quantum-box/example",
                "owner": "quantum-box", "name": "example"
            },
            "framework": "worker", "deploymentTarget": "cloudflare_workers",
            "worker": worker.clone()
        });
        for environment in ["production", "preview"] {
            let plans = build_app_apply_plans(
                vec![entry.clone()],
                "tn_01hjryxysgey07h5jz5wagqj0m",
                environment,
            )
            .unwrap();
            assert_eq!(
                plans[0].iac_manifest.as_ref().unwrap()["spec"]["worker"],
                worker
            );
        }
    }

    #[test]
    fn resource_declaration_keys_each_trigger_iac_manifest() {
        for (key, value) in [
            ("kvNamespaces", json!([{ "binding": "SESSIONS" }])),
            ("worker", json!({ "generateConfig": true })),
            ("resources", json!([])),
            ("d1Databases", json!([])),
            (
                "provisionedDatabase",
                json!({ "provider": "tidb", "engine": "mysql" }),
            ),
            ("r2Buckets", json!([])),
            ("customDomains", json!([])),
        ] {
            let mut preview = serde_json::Map::new();
            preview.insert(key.to_string(), value);
            let entry = json!({
                "name": "resource-app",
                "repository": {
                    "url": "https://github.com/quantum-box/resource-app",
                    "owner": "quantum-box",
                    "name": "resource-app"
                },
                "environments": {
                    "production": {},
                    "preview": Value::Object(preview)
                }
            });

            let plans =
                build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "production")
                    .unwrap();

            assert!(
                plans[0].iac_manifest.is_some(),
                "resource declaration {key} did not trigger an IaC manifest"
            );
        }
    }

    #[test]
    fn databases_declaration_triggers_iac_manifest_and_passes_through() {
        // PLT-3819: a base-level `databases` declaration must reach the
        // server-side ApplyManifest even when the app has no other IaC
        // trigger (no secret refs, auth, sentry, or resources).
        let entry = json!({
            "name": "courseboard-api",
            "repository": {
                "url": "https://github.com/quantum-box/courseboard",
                "owner": "quantum-box",
                "name": "courseboard"
            },
            "databases": [{
                "name": "tidb_courseboard_prod",
                "cluster": "txcloud",
                "provider": "tidb",
                "user": "courseboard_api"
            }]
        });

        let plans =
            build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "production")
                .unwrap();
        let manifest = plans[0]
            .iac_manifest
            .as_ref()
            .expect("databases declaration did not trigger an IaC manifest");

        assert_eq!(
            manifest["spec"]["databases"],
            json!([{
                "name": "tidb_courseboard_prod",
                "cluster": "txcloud",
                "provider": "tidb",
                "user": "courseboard_api"
            }])
        );
    }

    #[test]
    fn empty_databases_declaration_does_not_trigger_iac_manifest() {
        let entry = json!({
            "name": "plain-app",
            "repository": {
                "url": "https://github.com/quantum-box/plain-app",
                "owner": "quantum-box",
                "name": "plain-app"
            },
            "databases": []
        });

        let plans =
            build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "production")
                .unwrap();

        assert!(plans[0].iac_manifest.is_none());
    }

    #[test]
    fn cache_declaration_triggers_iac_manifest_and_passes_through() {
        // PLT-7354: only the server-side ApplyManifest stores cache
        // declarations, so a cache-only change must not take the direct
        // compute path, which drops the field.
        for cache in [
            json!({"rules": [{
                "name": "public-docs",
                "paths": ["/docs/*"],
                "methods": ["GET", "HEAD"],
                "edgeTtl": "respect-origin"
            }]}),
            json!({"rules": []}),
        ] {
            let entry = json!({
                "name": "plain-app",
                "repository": {
                    "url": "https://github.com/quantum-box/plain-app",
                    "owner": "quantum-box",
                    "name": "plain-app"
                },
                "cache": cache.clone()
            });

            let plans =
                build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "production")
                    .unwrap();
            let manifest = plans[0]
                .iac_manifest
                .as_ref()
                .expect("cache declaration did not trigger an IaC manifest");

            assert_eq!(manifest["spec"]["cache"], cache);
        }
    }

    #[test]
    fn messaging_declaration_triggers_iac_manifest_and_passes_through() {
        for (key, value) in [
            ("messaging", json!(true)),
            ("messaging", json!(false)),
            ("subscriptions", json!(["shop/order.placed"])),
            ("subscriptions", json!([])),
        ] {
            let mut entry = json!({
                "name": "plain-app",
                "repository": {
                    "url": "https://github.com/quantum-box/plain-app",
                    "owner": "quantum-box",
                    "name": "plain-app"
                }
            });
            entry[key] = value.clone();

            let plans =
                build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "production")
                    .unwrap();
            let manifest = plans[0]
                .iac_manifest
                .as_ref()
                .expect("messaging declaration did not trigger an IaC manifest");

            assert_eq!(manifest["spec"][key], value);
        }
    }

    #[test]
    fn direct_compute_apply_plan_rejects_invalid_cache_contract() {
        let entry = json!({
            "name": "plain-app",
            "cache": {"rules": [{
                "name": "public-docs",
                "paths": ["/docs/*"],
                "methods": ["POST"],
                "edgeTtl": "respect-origin"
            }]}
        });

        let error =
            match build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "production")
            {
                Ok(_) => panic!("direct compute apply must validate cache declarations"),
                Err(error) => error.to_string(),
            };

        assert!(error.contains("only GET and HEAD"), "{error}");
    }

    #[test]
    fn release_checks_only_rejects_invalid_cache_contract_before_api_request() {
        let manifest = json!({
            "spec": {
                "apps": [{
                    "name": "plain-app",
                    "cache": {"rules": [{
                        "name": "public-docs",
                        "paths": ["/docs/*"],
                        "methods": ["POST"],
                        "edgeTtl": "respect-origin"
                    }]}
                }]
            }
        });

        let error = select_release_checks_entry(&manifest, Some("plain-app"))
            .expect_err("release-checks-only must validate cache declarations")
            .to_string();

        assert!(error.contains("only GET and HEAD"), "{error}");
    }

    #[test]
    fn databases_in_environment_overlay_is_rejected() {
        // `databases` is a base-level, tenant-scoped declaration. An
        // overlay-level declaration would be silently ignored by the
        // server, so the resolver must fail loud instead.
        let entry = json!({
            "name": "courseboard-api",
            "environments": {
                "production": {
                    "databases": [{
                        "name": "tidb_courseboard_prod",
                        "cluster": "txcloud",
                        "provider": "tidb",
                        "user": "courseboard_api"
                    }]
                }
            }
        });

        let error =
            match build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "production")
            {
                Ok(_) => panic!("expected overlay validation to fail"),
                Err(error) => error,
            };
        assert!(error.to_string().contains("unsupported field databases"));
    }

    #[test]
    fn resolver_rejects_unsupported_keys_in_unselected_overlay() {
        let entry = json!({
            "name": "api",
            "environments": {
                "production": {},
                "preview": { "unsupportedResource": { "enabled": true } }
            }
        });

        let error = resolve_app_entry_for_environment(&entry, "production")
            .unwrap_err()
            .to_string();

        assert!(error.contains("environments.preview"));
        assert!(error.contains("unsupported field unsupportedResource"));
    }

    #[test]
    fn apply_plan_rejects_invalid_object_secret_fields() {
        for (field, expected) in [
            (json!(""), "must not be empty or contain '#'"),
            (json!("  "), "must not be empty or contain '#'"),
            (json!("DATABASE#URL"), "must not be empty or contain '#'"),
            (json!(42), "must be a string"),
        ] {
            let entry = json!({
                "name": "tachyon-field-api",
                "envVars": [{
                    "name": "DATABASE_URL",
                    "type": "credential",
                    "valueFrom": {
                        "secret": {
                            "path": "providers/tidb_field_preview",
                            "field": field
                        }
                    }
                }]
            });

            let error = plan_env_vars(&entry, "preview").unwrap_err().to_string();

            assert!(error.contains(expected), "unexpected error: {error}");
        }
    }

    #[test]
    fn apply_plan_rejects_secret_paths_outside_server_contract() {
        for (secret, expected) in [
            (
                json!({"path": "  ", "field": "DATABASE_URL"}),
                "must not be empty, contain empty segments, or use tenant prefixes",
            ),
            (
                json!({"path": "providers//tidb_field_preview", "field": "DATABASE_URL"}),
                "must not be empty, contain empty segments, or use tenant prefixes",
            ),
            (
                json!({"path": "tn_other/key", "field": "DATABASE_URL"}),
                "must not be empty, contain empty segments, or use tenant prefixes",
            ),
            (
                json!({"path": "providers/tidb/preview"}),
                "object field is required for paths other than '<vault>/<key>'",
            ),
            (
                json!("single_segment"),
                "object field is required for paths other than '<vault>/<key>'",
            ),
        ] {
            let entry = json!({
                "name": "tachyon-field-api",
                "envVars": [{
                    "name": "DATABASE_URL",
                    "type": "credential",
                    "valueFrom": { "secret": secret }
                }]
            });

            let error = plan_env_vars(&entry, "preview").unwrap_err().to_string();

            assert!(error.contains(expected), "unexpected error: {error}");
        }
    }

    #[test]
    fn apply_plan_accepts_null_object_secret_field_for_two_segment_path() {
        let entry = json!({
            "name": "tachyon-field-api",
            "envVars": [{
                "name": "DATABASE_URL",
                "type": "credential",
                "valueFrom": {
                    "secret": {
                        "path": "providers/tidb_field_preview",
                        "field": null
                    }
                }
            }]
        });

        let plan = plan_env_vars(&entry, "preview").unwrap();

        assert_eq!(plan.secret_refs.len(), 1);
        assert_eq!(plan.secret_refs[0].key, "DATABASE_URL");
    }

    #[test]
    fn apply_plan_fails_closed_when_selected_overlay_is_missing() {
        let entry = json!({
            "name": "tachyon-field-api",
            "repository": {
                "url": "https://github.com/quantum-box/tachyonfield",
                "owner": "quantum-box",
                "name": "tachyonfield"
            },
            "environments": {
                "production": {}
            }
        });

        let error =
            match build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "preview") {
                Ok(_) => panic!("missing environment overlay must fail closed"),
                Err(error) => error.to_string(),
            };

        assert!(error.contains("environments.preview is not defined"));
        assert!(error.contains("refusing to apply the unresolved base entry"));
    }

    #[test]
    fn apply_plan_requires_explicit_target_for_staging_env_vars() {
        let entry = json!({
            "name": "tachyon-field-api",
            "repository": {
                "url": "https://github.com/quantum-box/tachyonfield",
                "owner": "quantum-box",
                "name": "tachyonfield"
            },
            "environments": {
                "staging": {
                    "envVars": [{
                        "name": "DATABASE_URL",
                        "type": "credential",
                        "valueFrom": {
                            "secret": "providers/tidb_field_staging#DATABASE_URL"
                        }
                    }]
                }
            }
        });

        let error =
            match build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "staging") {
                Ok(_) => panic!("staging env vars without target must fail closed"),
                Err(error) => error.to_string(),
            };

        assert!(error.contains("env var DATABASE_URL in environment staging"));
        assert!(error.contains("must define target explicitly"));
    }

    #[test]
    fn apply_plan_accepts_explicit_target_for_staging_env_vars() {
        let entry = json!({
            "name": "tachyon-field-api",
            "repository": {
                "url": "https://github.com/quantum-box/tachyonfield",
                "owner": "quantum-box",
                "name": "tachyonfield"
            },
            "environments": {
                "staging": {
                    "envVars": [{
                        "name": "DATABASE_URL",
                        "type": "credential",
                        "target": "preview",
                        "valueFrom": {
                            "secret": "providers/tidb_field_staging#DATABASE_URL"
                        }
                    }]
                }
            }
        });

        let plans =
            build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "staging").unwrap();

        assert_eq!(plans[0].env_plan.secret_refs[0].target, "preview");
    }

    #[test]
    fn staging_aliases_require_explicit_env_target() {
        for environment in ["Staging", " STAGE ", " staging "] {
            let error = default_env_target(environment).unwrap_err().to_string();
            assert!(error.contains("no safe implicit env var target"));
        }
    }

    #[test]
    fn sentry_only_preview_plan_carries_apply_target() {
        let entry = json!({
            "name": "fieldadmin",
            "repository": {
                "url": "https://github.com/quantum-box/tachyonfield",
                "owner": "quantum-box",
                "name": "tachyonfield"
            },
            "environments": {
                "preview": {
                    "integrations": {
                        "sentry": { "project": "fieldadmin-preview" }
                    }
                }
            }
        });

        let plans =
            build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "preview").unwrap();

        assert!(plans[0].sentry_plan.is_some());
        assert_eq!(
            plans[0].iac_manifest.as_ref().unwrap()["spec"]["applyTarget"],
            "preview"
        );
    }

    /// The generated-env target guard survives the removal of `auth`
    /// (ADR-0105); Sentry is now its only trigger.
    #[test]
    fn staging_sentry_integration_is_rejected_without_safe_target() {
        let entry = json!({
            "name": "fieldadmin",
            "repository": {
                "url": "https://github.com/quantum-box/tachyonfield",
                "owner": "quantum-box",
                "name": "tachyonfield"
            },
            "environments": {
                "staging": {
                    "integrations": {
                        "sentry": { "project": "fieldadmin-staging" }
                    }
                }
            }
        });

        let error =
            match build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "staging") {
                Ok(_) => panic!("staging generated env vars must fail closed"),
                Err(error) => error.to_string(),
            };

        assert!(error.contains("no safe target for generated Sentry env vars"));
    }

    #[test]
    fn staging_sentry_with_explicit_env_vars_is_allowed() {
        let entry = json!({
            "name": "fieldadmin",
            "repository": {
                "url": "https://github.com/quantum-box/tachyonfield",
                "owner": "quantum-box",
                "name": "tachyonfield"
            },
            "environments": {
                "staging": {
                    "integrations": {
                        "sentry": { "project": "fieldadmin-staging" }
                    },
                    "envVars": [
                        {
                            "name": "NEXT_PUBLIC_SENTRY_DSN",
                            "type": "credential",
                            "target": "preview",
                            "valueFrom": { "secret": "sentry/public_dsn" }
                        },
                        {
                            "name": "SENTRY_DSN",
                            "type": "credential",
                            "target": "preview",
                            "valueFrom": { "secret": "sentry/server_dsn" }
                        }
                    ]
                }
            }
        });

        let plans =
            build_app_apply_plans(vec![entry], "tn_01ks18jhh1xvggktfzjx5jqsen", "staging").unwrap();

        assert!(plans[0]
            .sentry_plan
            .as_ref()
            .is_some_and(|plan| plan.env_vars.is_empty()));
    }

    #[test]
    fn environment_overlay_cannot_rename_app() {
        let entry = json!({
            "name": "api",
            "repository": {
                "url": "https://github.com/quantum-box/tachyonfield",
                "owner": "quantum-box",
                "name": "tachyonfield"
            },
            "environments": {
                "preview": { "name": "admin" }
            }
        });

        let error = resolve_app_entry_for_environment(&entry, "preview")
            .unwrap_err()
            .to_string();

        assert!(error.contains("unsupported field name"));
    }

    #[test]
    fn apply_manifest_success_false_is_rejected() {
        let error = ensure_apply_manifest_succeeded(&json!({
            "applyManifest": { "success": false }
        }))
        .unwrap_err()
        .to_string();

        assert!(error.contains("did not report success"));
    }

    #[test]
    fn all_target_secret_does_not_satisfy_preview_ref() {
        let current = BTreeSet::from([("DATABASE_URL".to_string(), "all".to_string())]);
        let required = vec![SecretEnvRef {
            key: "DATABASE_URL".to_string(),
            target: "preview".to_string(),
        }];

        assert_eq!(
            missing_secret_refs(&current, &required),
            vec!["DATABASE_URL(preview)".to_string()]
        );
    }

    #[test]
    fn update_body_clears_optional_fields_removed_by_overlay() {
        let existing: AppResponse = serde_json::from_value(json!({
            "id": "app_field",
            "name": "field",
            "build_command": "pnpm build:production",
            "install_command": "pnpm install",
            "watch_paths": ["apps/field/**"],
            "buildspec_strategy": "repo:.codebuild/production.yml"
        }))
        .unwrap();
        let body = json!({
            "name": "field",
            "repository_url": "https://github.com/quantum-box/tachyonfield",
            "repository_owner": "quantum-box",
            "repository_name": "tachyonfield",
            "default_branch": "main",
            "framework": "vite",
            "deployment_target": "cloudflare_pages"
        });

        let update = app_api_body_with_clears(Some(&existing), &body);
        let (action, changed) = classify_app_action(Some(&existing), &update);

        assert_eq!(update["build_command"], "");
        assert_eq!(update["install_command"], "");
        assert_eq!(update["watch_paths"], json!([]));
        assert_eq!(update["buildspec_strategy"], "inline");
        assert_eq!(action, ApplyAction::Update);
        assert!(changed.contains(&"build_command".to_string()));
        assert!(changed.contains(&"install_command".to_string()));
        assert!(changed.contains(&"watch_paths".to_string()));
        assert!(changed.contains(&"buildspec_strategy".to_string()));
    }

    #[test]
    fn build_runner_backend_preflight_rejects_unavailable_manifest_backend() {
        let plans = vec![AppApplyPlan {
            name: "field".to_string(),
            body: json!({}),
            env_plan: EnvPlan::default(),
            iac_manifest: None,
            sentry_plan: None,
            runner_backend: Some("kubernetes_kata".to_string()),
        }];
        let availability = BuildRunnerBackendAvailabilityResponse {
            default_backend: None,
            backends: vec![
                BuildRunnerBackendStatusResponse {
                    backend: "codebuild".to_string(),
                    available: true,
                },
                BuildRunnerBackendStatusResponse {
                    backend: "kubernetes_kata".to_string(),
                    available: false,
                },
            ],
        };

        let error = validate_build_runner_backend_availability(&plans, &availability)
            .unwrap_err()
            .to_string();

        assert!(error.contains("build runner backend preflight failed"));
        assert!(error.contains("field"));
        assert!(error.contains("runnerBackend=kubernetes_kata"));
    }

    #[test]
    fn build_runner_backend_preflight_uses_server_default_backend() {
        let plans = vec![AppApplyPlan {
            name: "field".to_string(),
            body: json!({}),
            env_plan: EnvPlan::default(),
            iac_manifest: None,
            sentry_plan: None,
            runner_backend: None,
        }];
        let availability = BuildRunnerBackendAvailabilityResponse {
            default_backend: Some("kubernetes_kata".to_string()),
            backends: vec![BuildRunnerBackendStatusResponse {
                backend: "kubernetes_kata".to_string(),
                available: false,
            }],
        };

        let error = validate_build_runner_backend_availability(&plans, &availability)
            .unwrap_err()
            .to_string();

        assert!(error.contains("runnerBackend=kubernetes_kata"));
    }

    #[test]
    fn build_runner_backend_preflight_allows_provider_default_without_server_default() {
        let plans = vec![AppApplyPlan {
            name: "field".to_string(),
            body: json!({}),
            env_plan: EnvPlan::default(),
            iac_manifest: None,
            sentry_plan: None,
            runner_backend: None,
        }];
        let availability = BuildRunnerBackendAvailabilityResponse {
            default_backend: None,
            backends: vec![],
        };

        validate_build_runner_backend_availability(&plans, &availability).unwrap();
    }

    #[test]
    fn plan_env_vars_stores_compute_deployment_refs_as_server_resolved_plain_values() {
        let entry = json!({
            "name": "fieldv2",
            "envVars": [
                {
                    "name": "VITE_FIELD_API_BASE_URL",
                    "value": "https://ignored.example",
                    "valueFrom": {
                        "computeDeploymentRef": {
                            "appName": "tachyon-field-api",
                            "field": "publicUrl"
                        }
                    }
                }
            ]
        });

        let plan = plan_env_vars(&entry, "production").unwrap();

        assert_eq!(plan.plain.len(), 1);
        assert_eq!(plan.plain[0].key, "VITE_FIELD_API_BASE_URL");
        assert_eq!(
            plan.plain[0].value,
            "$compute_deployment_ref:tachyon-field-api:publicUrl"
        );
        assert_eq!(plan.plain[0].is_secret, Some(false));
        assert!(plan.secret_refs.is_empty());
        assert!(plan.internal_service_refs.is_empty());
    }

    #[test]
    fn plan_env_vars_rejects_incomplete_compute_deployment_refs() {
        let entry = json!({
            "name": "fieldv2",
            "envVars": [
                {
                    "name": "VITE_FIELD_API_BASE_URL",
                    "valueFrom": { "computeDeploymentRef": { "appName": "tachyon-field-api" } }
                }
            ]
        });

        let error = plan_env_vars(&entry, "production").unwrap_err().to_string();
        assert!(error.contains("computeDeploymentRef.field"), "{error}");
    }

    #[test]
    fn plan_env_vars_collects_internal_service_refs_for_preflight() {
        let entry = json!({
            "name": "fieldadmin",
            "envVars": [
                {
                    "name": "TACHYON_FIELD_API_URL",
                    "valueFrom": {
                        "internalService": {
                            "appName": "tachyon-field-api",
                            "field": "url"
                        }
                    }
                }
            ]
        });

        let plan = plan_env_vars(&entry, "production").unwrap();

        assert!(plan.plain.is_empty());
        assert!(plan.secret_refs.is_empty());
        assert!(plan.server_managed_credentials.is_empty());
        assert_eq!(
            plan.internal_service_refs,
            vec![InternalServiceRefPlan {
                key: "TACHYON_FIELD_API_URL".to_string(),
                app_name: "tachyon-field-api".to_string(),
                field: Some("url".to_string()),
            }]
        );
    }

    #[test]
    fn select_app_entries_rejects_duplicate_app_names_across_documents() {
        let (_tmp, path) = write_manifest(
            r#"
kind: CloudApps
spec:
  apps:
    - name: fieldadmin
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
---
kind: CloudApps
spec:
  apps:
    - name: fieldadmin
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
"#,
        );

        let manifest = load_cloud_apps_manifest(&path).unwrap();
        let error = select_app_entries(&manifest, Some("fieldadmin"))
            .unwrap_err()
            .to_string();

        assert!(error.contains("multiple CloudApps documents contain app fieldadmin"));
    }

    #[test]
    fn prune_decision_deletes_only_after_an_explicit_yes() {
        // (prune, auto_approve, dry_run, interactive)
        assert_eq!(
            prune_decision(false, false, false, true),
            PruneDecision::ListOnly
        );
        assert_eq!(
            prune_decision(true, true, true, false),
            PruneDecision::ListOnly
        );
        assert_eq!(prune_decision(true, false, false, true), PruneDecision::Ask);
        assert_eq!(
            prune_decision(true, false, false, false),
            PruneDecision::RefuseNonInteractive
        );
        assert_eq!(
            prune_decision(true, true, false, false),
            PruneDecision::Delete
        );
    }

    #[test]
    fn undeclared_apps_are_the_live_apps_missing_from_the_manifest() {
        let live: Vec<AppResponse> = serde_json::from_value(json!([
            {"id": "app_a", "name": "kept"},
            {"id": "app_b", "name": "old-help", "deployment_target": "cloudflare_pages", "framework": "nextjs"},
        ]))
        .unwrap();
        let declared = BTreeSet::from(["kept", "new-app"]);

        let undeclared = undeclared_apps(&live, &declared);

        assert_eq!(undeclared.len(), 1);
        assert_eq!(undeclared[0].id, "app_b");
        assert_eq!(app_kind(undeclared[0]), "cloudflare_pages/nextjs");
    }

    #[test]
    fn delete_failure_message_gives_retry_by_id_and_pages_steps() {
        let message = delete_failure_message(
            "app_b",
            Some("old-help"),
            "503: Pages project old-help cleanup failed: code 8000076",
        );
        assert!(message.contains("tachyon compute apps delete app_b"));
        assert!(message.contains("wrangler pages deployment list --project-name old-help"));

        let other = delete_failure_message("app_b", None, "503: route cleanup failed");
        assert!(other.contains("tachyon compute apps delete app_b"));
        assert!(!other.contains("wrangler"));
    }
}
