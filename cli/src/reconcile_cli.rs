use anyhow::Result;
use clap::Args;
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;
use tachyon_sdk::apis::configuration::Configuration;

use crate::commands::auth::manifest as auth_manifest;
use crate::compute_cli;

#[derive(Debug, Clone, Args)]
pub struct ReconcileArgs {
    /// Manifest file path. When omitted, tachyon.yml and .tachyon/manifests are discovered.
    #[arg(short = 'f', long)]
    pub file: Option<PathBuf>,

    /// Preview changes without making API calls (plan mode)
    #[arg(long)]
    pub dry_run: bool,

    /// Target app name to select from a multi-app CloudApps manifest
    #[arg(long)]
    pub app: Option<String>,

    /// Environment label for CloudApps reconcile
    #[arg(long, default_value = "sandbox")]
    pub environment: String,

    /// Change-control approval token for protected production reconciles.
    ///
    /// Optional for self-tenant operations (authorized server-side by
    /// tenant permissions); required by the server for change-control
    /// protected tenants. Verified fail-fast, forwarded as a dedicated
    /// header, and never printed.
    #[arg(
        long = "change-control-token",
        env = "TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN",
        hide_env_values = true
    )]
    pub change_control_token: Option<String>,

    /// Remove resources absent from the CloudApps manifest
    /// (auth prune is unsupported – no delete endpoint)
    #[arg(long)]
    pub prune: bool,

    /// Output as JSON
    #[arg(long)]
    pub json: bool,
}

#[allow(dead_code)]
pub async fn run(args: &ReconcileArgs, config: &Configuration, tenant_id: &str) -> Result<()> {
    // --- 1. Cloud Apps reconcile ---
    // Only run if the file exists and contains a CloudApps / CloudApp manifest.
    let cloud_apps_file = args
        .file
        .clone()
        .unwrap_or_else(|| PathBuf::from("tachyon.yml"));
    if is_cloud_apps_manifest(&cloud_apps_file) {
        if !args.json {
            println!("=== Cloud Apps Reconcile ===");
        }
        let apps_args = compute_cli::ComputeArgs {
            command: compute_cli::ComputeCommand::Apps {
                command: compute_cli::AppsCommand::Apply {
                    file: cloud_apps_file.clone(),
                    app: args.app.clone(),
                    environment: args.environment.clone(),
                    change_control_token: args.change_control_token.clone(),
                    release_checks_only: false,
                    dry_run: args.dry_run,
                    // Reconcile lists undeclared apps but never deletes.
                    prune: false,
                    auto_approve: false,
                },
            },
        };
        compute_cli::run(&apps_args, config, tenant_id, None, None).await?;
        if !args.json {
            println!();
        }
    } else if !args.json {
        println!(
            "Cloud Apps: {} not found or not a CloudApps manifest, skipped.",
            cloud_apps_file.display()
        );
    }

    // --- 2. Auth manifest reconcile ---
    // Auto-discovers auth manifest from tachyon.yml auth.manifest section
    // and .tachyon/manifests/**/*.yml.  Silently skipped if nothing is found.
    let auth_result = auth_manifest::reconcile(
        config,
        tenant_id,
        args.dry_run,
        None, // auto-discovery; --file is for Cloud Apps
        args.prune,
        args.json,
    )
    .await?;

    if auth_result.is_none() && !args.json {
        println!("Auth manifest: none found, skipped.");
    }

    Ok(())
}

/// Returns true when `path` is a YAML file whose top-level `kind` is
/// `CloudApps` or `CloudApp`.  Never panics – any I/O or parse failure
/// returns false so the reconcile step is silently skipped.
#[allow(dead_code)]
fn is_cloud_apps_manifest(path: &std::path::Path) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    for document in serde_yaml::Deserializer::from_str(&content) {
        let Ok(value) = Value::deserialize(document) else {
            return false;
        };
        if matches!(
            value.get("kind").and_then(Value::as_str),
            Some("CloudApps") | Some("CloudApp")
        ) {
            return true;
        }
    }
    false
}
