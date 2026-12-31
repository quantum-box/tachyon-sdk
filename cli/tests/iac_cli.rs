use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use tempfile::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tachyon")
}

fn isolated_command(home: &Path) -> Command {
    let mut cmd = Command::new(bin());
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("TACHYON_TENANT_ID", "tn_test1234567890")
        .env("TACHYON_API_KEY", "test-token")
        .env_remove("TACHYON_IAC_APPLY_API_KEY")
        .env_remove("TACHYON_CONFIG")
        .env_remove("TACHYON_PROFILE")
        .env_remove("TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN")
        .env_remove("TACHYON_CHANGE_CONTROL_VERIFICATION_KEY");
    cmd
}

/// Structurally valid fixture accepted by the client-side verifier when no
/// local HMAC key is configured. This is not a real approval credential.
fn production_change_control_token() -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;

    let payload = r#"{"ref":"PLT-3160-test","env":"production","exp":4102444800}"#;
    format!("tcct.v1.{}.fixture", URL_SAFE_NO_PAD.encode(payload))
}

fn history_response(revision: Option<i32>) -> String {
    let history = revision
        .map(|revision| {
            vec![json!({
                "revision": revision,
                "contentHash": "fixture-content-hash",
                "appliedBy": "test-runner",
                "appliedAt": "2026-08-06T00:00:00Z",
                "manifest": "{}",
            })]
        })
        .unwrap_or_default();
    json!({ "data": { "manifestHistory": history } }).to_string()
}

fn start_graphql_server(
    responses: Vec<String>,
) -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        for body in responses {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // The listener is nonblocking so the loop can time out; on macOS the
                        // accepted stream inherits that, so reads would fail with WouldBlock.
                        stream.set_nonblocking(false).unwrap();
                        let mut buf = [0_u8; 16_384];
                        let n = stream.read(&mut buf).unwrap();
                        tx.send(String::from_utf8_lossy(&buf[..n]).to_string())
                            .unwrap();

                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        stream.write_all(response.as_bytes()).unwrap();
                        break;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            tx.send(String::new()).unwrap();
                            return;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("accept graphql request: {err}"),
                }
            }
        }
    });
    (url, rx, handle)
}

fn request_body(request: &str) -> &str {
    request
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap()
}

fn has_bearer_token(request: &str, token: &str) -> bool {
    let expected = format!("Bearer {token}");
    request.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("authorization") && value.trim() == expected
        })
    })
}

fn request_json(request: &str) -> serde_json::Value {
    serde_json::from_str(request_body(request)).unwrap()
}

#[test]
fn grants_list_reads_tenant_grants() {
    let tmp = TempDir::new().unwrap();
    let response = json!({
        "grants": [{
            "id": "igr_test",
            "status": "active",
            "resource_scope": {"kind": "list", "resources": ["quantum-box/tachyon-apps"]},
            "managed_by_connection": false,
            "installation": {
                "id": "ins_test",
                "provider": "github",
                "kind": "organization",
                "status": "active",
                "external_installation_id": "12345",
                "external_account_name": "quantum-box"
            },
            "created_at": "2026-09-22T00:00:00Z",
            "updated_at": "2026-09-22T00:00:00Z",
            "revoked_at": null
        }]
    })
    .to_string();
    let (api_url, rx, handle) = start_graphql_server(vec![response]);

    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args(["iac", "grants", "list", "--json"])
        .output()
        .expect("list tenant grants");

    assert!(
        output.status.success(),
        "grant list failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let request = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.join().unwrap();
    assert!(request.starts_with("GET /v1/integrations/grants "));
    let stdout: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout[0]["id"], "igr_test");
    assert_eq!(stdout[0]["resource_scope"]["kind"], "list");
}

#[test]
fn grants_create_posts_tenant_grant_contract() {
    let tmp = TempDir::new().unwrap();
    let response = json!({
        "id": "igr_test",
        "status": "active",
        "resource_scope": {"kind": "list", "resources": ["quantum-box/tachyon-apps"]},
        "managed_by_connection": false,
        "installation": {
            "id": "ins_test",
            "provider": "github",
            "kind": "organization",
            "status": "active",
            "external_installation_id": "12345",
            "external_account_name": "quantum-box"
        },
        "created_at": "2026-09-22T00:00:00Z",
        "updated_at": "2026-09-22T00:00:00Z",
        "revoked_at": null
    })
    .to_string();
    let (api_url, rx, handle) = start_graphql_server(vec![response]);
    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "iac",
            "grants",
            "create",
            "--provider",
            "github",
            "--installation-id",
            "12345",
            "--verification",
            "gv1_test",
            "--repo",
            "quantum-box/tachyon-apps",
            "--json",
        ])
        .output()
        .expect("create tenant grant");
    assert!(output.status.success(), "grant create failed: {output:?}");
    let request = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.join().unwrap();
    assert!(request.starts_with("POST /v1/integrations/grants "));
    assert_eq!(
        request_json(&request),
        json!({
            "provider": "github",
            "installation_id": "12345",
            "verification": "gv1_test",
            "resource_scope": {
                "kind": "list",
                "resources": ["quantum-box/tachyon-apps"]
            }
        })
    );
}

#[test]
fn grants_set_scope_patches_scope_contract() {
    let tmp = TempDir::new().unwrap();
    let response = json!({
        "id": "igr_test",
        "status": "active",
        "resource_scope": {"kind": "all"},
        "managed_by_connection": false,
        "installation": {
            "id": "ins_test",
            "provider": "github",
            "kind": "organization",
            "status": "active",
            "external_installation_id": "12345",
            "external_account_name": "quantum-box"
        },
        "created_at": "2026-09-22T00:00:00Z",
        "updated_at": "2026-09-22T00:00:00Z",
        "revoked_at": null
    })
    .to_string();
    let (api_url, rx, handle) = start_graphql_server(vec![response]);
    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args(["iac", "grants", "set-scope", "igr_test", "--all", "--json"])
        .output()
        .expect("set tenant grant scope");
    assert!(output.status.success(), "grant scope failed: {output:?}");
    let request = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.join().unwrap();
    assert!(request.starts_with("PATCH /v1/integrations/grants/igr_test/scope "));
    assert_eq!(
        request_json(&request),
        json!({"resource_scope": {"kind": "all"}})
    );
}

#[test]
fn grants_revoke_deletes_tenant_grant() {
    let tmp = TempDir::new().unwrap();
    let response = json!({
        "id": "igr_test",
        "status": "revoked",
        "resource_scope": {"kind": "all"},
        "managed_by_connection": false,
        "installation": {
            "id": "ins_test",
            "provider": "github",
            "kind": "organization",
            "status": "active",
            "external_installation_id": "12345",
            "external_account_name": "quantum-box"
        },
        "created_at": "2026-09-22T00:00:00Z",
        "updated_at": "2026-09-22T00:00:00Z",
        "revoked_at": "2026-09-22T00:00:00Z"
    })
    .to_string();
    let (api_url, rx, handle) = start_graphql_server(vec![response]);
    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args(["iac", "grants", "revoke", "igr_test", "--json"])
        .output()
        .expect("revoke tenant grant");
    assert!(output.status.success(), "grant revoke failed: {output:?}");
    let request = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.join().unwrap();
    assert!(request.starts_with("DELETE /v1/integrations/grants/igr_test "));
    let stdout: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout["status"], "revoked");
}

fn has_change_control_header(request: &str) -> bool {
    request.lines().any(|line| {
        line.to_ascii_lowercase()
            .starts_with("x-tachyon-change-control-token:")
    })
}

fn assert_mutation_contract(
    request: &str,
    operation: &str,
    expected_revision: Option<i32>,
    token: Option<&str>,
) {
    let body = request_json(request);
    assert!(
        body.get("query")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|query| query.contains(operation)),
        "unexpected GraphQL operation"
    );
    assert_eq!(has_change_control_header(request), token.is_some());
    if let Some(token) = token {
        assert!(!request_body(request).contains(token));
    }
    if let Some(expected_revision) = expected_revision {
        assert_eq!(
            body.pointer("/variables/input/expectedRevision")
                .and_then(serde_json::Value::as_i64),
            Some(i64::from(expected_revision))
        );
    }
}

#[test]
fn iac_apply_reconciles_no_change_manifest() {
    let tmp = TempDir::new().unwrap();
    let manifest = json!({
        "apiVersion": "apps.tachy.one/v1alpha",
        "kind": "CloudApp",
        "metadata": {
            "tenantId": "tn_test1234567890",
            "name": "fieldadmin"
        },
        "spec": {
            "envVars": []
        }
    });
    let manifest_path = tmp.path().join("tachyon.json");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let state_path = tmp.path().join("tachyon.tfstate");
    fs::write(
        &state_path,
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "serial": 1,
            "lineage": "ln_test",
            "resources": [{
                "kind": "CloudApp",
                "name": "fieldadmin",
                "content_hash": "already-applied",
                "manifest": manifest,
                "applied_at": "2026-06-17T00:00:00Z"
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let (api_url, rx, handle) = start_graphql_server(vec![
        history_response(Some(9)),
        r#"{"data":{"applyManifest":{"success":true,"serviceAccountsCreated":[],"serviceAccountsModified":[],"providersApplied":[],"seedDataTables":[]}}}"#.to_string(),
    ]);

    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "iac",
            "apply",
            "--file",
            manifest_path.to_str().unwrap(),
            "--state",
            state_path.to_str().unwrap(),
        ])
        .output()
        .expect("run tachyon iac apply");

    assert!(
        output.status.success(),
        "iac apply failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let preflight = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let req = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.join().unwrap();
    assert!(request_body(&preflight).contains("manifestHistory"));
    assert!(!has_change_control_header(&preflight));
    assert!(
        req.starts_with("POST /v1/graphql "),
        "unexpected request: {req}"
    );
    assert!(req.contains("applyManifest"));
    assert!(!req.contains("saveManifest"));

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Reconciled: CloudApp / fieldadmin (no manifest changes)"));
}

fn run_iac_apply_contract(token: Option<&str>, apply_api_key: Option<&str>) {
    let tmp = TempDir::new().unwrap();
    let manifest_path = tmp.path().join("tachyon.json");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&json!({
            "apiVersion": "apps.tachy.one/v1alpha",
            "kind": "CloudApp",
            "metadata": { "name": "fieldadmin" },
            "spec": { "envVars": [] }
        }))
        .unwrap(),
    )
    .unwrap();
    let state_path = tmp.path().join("tachyon.tfstate");
    let (api_url, rx, handle) = start_graphql_server(vec![
        history_response(Some(7)),
        r#"{"data":{"saveManifest":{"kind":"CloudApp"}}}"#.to_string(),
        r#"{"data":{"applyManifest":{"success":true,"serviceAccountsCreated":[],"serviceAccountsModified":[],"providersApplied":[],"seedDataTables":[]}}}"#.to_string(),
    ]);

    let mut command = isolated_command(tmp.path());
    command.env("TACHYON_API_URL", api_url).args([
        "iac",
        "apply",
        "--file",
        manifest_path.to_str().unwrap(),
        "--state",
        state_path.to_str().unwrap(),
    ]);
    if let Some(token) = token {
        command.env("TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN", token);
    }
    if let Some(apply_api_key) = apply_api_key {
        command.env("TACHYON_IAC_APPLY_API_KEY", apply_api_key);
    }
    let output = command.output().expect("run tachyon iac apply");
    assert!(
        output.status.success(),
        "iac apply failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let preflight = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let save = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let apply = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.join().unwrap();
    assert!(request_body(&preflight).contains("manifestHistory"));
    assert!(has_bearer_token(&preflight, "test-token"));
    assert!(!has_change_control_header(&preflight));
    let expected_write_key = apply_api_key.unwrap_or("test-token");
    assert!(has_bearer_token(&save, expected_write_key));
    assert!(has_bearer_token(&apply, expected_write_key));
    assert_mutation_contract(&save, "saveManifest", Some(7), token);
    assert_mutation_contract(&apply, "applyManifest", None, token);
    if let Some(token) = token {
        assert!(!String::from_utf8_lossy(&output.stdout).contains(token));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(token));
    }
}

#[test]
fn iac_apply_forwards_token_and_expected_revision() {
    let token = production_change_control_token();
    run_iac_apply_contract(Some(&token), None);
}

#[test]
fn iac_apply_without_token_keeps_compatibility_and_sends_revision() {
    run_iac_apply_contract(None, None);
}

#[test]
fn iac_apply_uses_separate_read_and_write_api_keys() {
    run_iac_apply_contract(None, Some("apply-only-token"));
}

fn run_iac_rollback_contract(token: Option<&str>) {
    let tmp = TempDir::new().unwrap();
    let (api_url, rx, handle) = start_graphql_server(vec![
        history_response(Some(11)),
        r#"{"data":{"rollbackManifest":{"kind":"CloudApp"}}}"#.to_string(),
    ]);

    let mut command = isolated_command(tmp.path());
    command.env("TACHYON_API_URL", api_url).args([
        "iac",
        "rollback",
        "--kind",
        "CloudApp",
        "--name",
        "fieldadmin",
        "--revision",
        "4",
    ]);
    if let Some(token) = token {
        command.env("TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN", token);
    }
    let output = command.output().expect("run tachyon iac rollback");
    assert!(
        output.status.success(),
        "iac rollback failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let preflight = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let rollback = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.join().unwrap();
    assert!(request_body(&preflight).contains("manifestHistory"));
    assert!(!has_change_control_header(&preflight));
    assert_mutation_contract(&rollback, "rollbackManifest", Some(11), token);
    if let Some(token) = token {
        assert!(!String::from_utf8_lossy(&output.stdout).contains(token));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(token));
    }
}

#[test]
fn iac_rollback_forwards_token_and_expected_revision() {
    let token = production_change_control_token();
    run_iac_rollback_contract(Some(&token));
}

#[test]
fn iac_rollback_without_token_keeps_compatibility_and_sends_revision() {
    run_iac_rollback_contract(None);
}

#[test]
fn iac_mutation_help_documents_safe_token_input() {
    let tmp = TempDir::new().unwrap();
    for command in ["apply", "rollback"] {
        let output = isolated_command(tmp.path())
            .env(
                "TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN",
                "help-secret-marker",
            )
            .args(["iac", command, "--help"])
            .output()
            .expect("show iac mutation help");
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("--change-control-token"));
        assert!(stdout.contains("TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN"));
        assert!(stdout.contains("Optional during the compatibility rollout"));
        assert!(!stdout.contains("help-secret-marker"));
    }
}

#[test]
fn iac_help_omits_retired_seed_commands() {
    let tmp = TempDir::new().unwrap();
    let output = isolated_command(tmp.path())
        .args(["iac", "--help"])
        .output()
        .expect("show iac help");
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(!help.contains("import-seed"));
    assert!(!help.contains("verify-seed"));
}

#[test]
fn iac_apply_rejects_invalid_token_before_api_access() {
    let tmp = TempDir::new().unwrap();
    let manifest_path = tmp.path().join("tachyon.json");
    fs::write(
        &manifest_path,
        r#"{"kind":"CloudApp","metadata":{"name":"fieldadmin"},"spec":{}}"#,
    )
    .unwrap();

    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", "http://127.0.0.1:9")
        .env(
            "TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN",
            "invalid-token-marker",
        )
        .args(["iac", "apply", "--file", manifest_path.to_str().unwrap()])
        .output()
        .expect("run tachyon iac apply with invalid token");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("not a valid approval token"));
    assert!(!stderr.contains("invalid-token-marker"));
    assert!(!stderr.contains("connection refused"));
}

#[test]
fn iac_apply_cas_conflict_does_not_update_local_state() {
    let tmp = TempDir::new().unwrap();
    let manifest_path = tmp.path().join("tachyon.json");
    fs::write(
        &manifest_path,
        r#"{"kind":"CloudApp","metadata":{"name":"fieldadmin"},"spec":{}}"#,
    )
    .unwrap();
    let state_path = tmp.path().join("tachyon.tfstate");
    let (api_url, rx, handle) = start_graphql_server(vec![
        history_response(Some(7)),
        r#"{"errors":[{"message":"manifest serving revision changed; re-plan"}]}"#.to_string(),
    ]);

    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "iac",
            "apply",
            "--file",
            manifest_path.to_str().unwrap(),
            "--state",
            state_path.to_str().unwrap(),
        ])
        .output()
        .expect("run tachyon iac apply with CAS conflict");

    assert!(!output.status.success());
    let preflight = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let save = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.join().unwrap();
    assert!(request_body(&preflight).contains("manifestHistory"));
    assert_mutation_contract(&save, "saveManifest", Some(7), None);
    assert!(!state_path.exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("re-plan"));
}

fn write_feature_flags_manifest(dir: &Path) -> std::path::PathBuf {
    let manifest_path = dir.join("tachyon.json");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&json!({
            "apiVersion": "apps.tachy.one/v1alpha",
            "kind": "FeatureFlags",
            "metadata": { "name": "field-flags" },
            "spec": { "flags": [
                { "key": "feature.field.smoke", "name": "Smoke", "enabled": true }
            ] }
        }))
        .unwrap(),
    )
    .unwrap();
    manifest_path
}

fn run_iac_apply_with(
    manifest_path: &Path,
    home: &Path,
    responses: Vec<String>,
) -> (std::process::Output, Vec<String>) {
    let state_path = home.join("tachyon.tfstate");
    let expected_requests = responses.len();
    let (api_url, rx, handle) = start_graphql_server(responses);
    let output = isolated_command(home)
        .env("TACHYON_API_URL", api_url)
        .args([
            "iac",
            "apply",
            "--file",
            manifest_path.to_str().unwrap(),
            "--state",
            state_path.to_str().unwrap(),
        ])
        .output()
        .expect("run tachyon iac apply");
    let requests = (0..expected_requests)
        .map(|_| rx.recv_timeout(Duration::from_secs(1)).unwrap())
        .collect();
    handle.join().unwrap();
    (output, requests)
}

// PLT-3399 (S3399-2): a FeatureFlags apply prints each entry, so a flag that
// was created OFF or refused is visible next to "Applied".
#[test]
fn iac_apply_prints_feature_flag_entries() {
    let tmp = TempDir::new().unwrap();
    let manifest_path = write_feature_flags_manifest(tmp.path());
    let (output, requests) = run_iac_apply_with(
        &manifest_path,
        tmp.path(),
        vec![
            history_response(None),
            r#"{"data":{"saveManifest":{"kind":"FeatureFlags"}}}"#.to_string(),
            json!({"data": {"applyManifest": {
                "success": true,
                "serviceAccountsCreated": 0,
                "serviceAccountsModified": 0,
                "providersApplied": [],
                "seedDataTables": [],
                "featureFlagEntries": [{
                    "manifestName": "field-flags",
                    "tenantId": "tn_test1234567890",
                    "flagKey": "feature.field.smoke",
                    "outcome": "CREATED",
                    "enabled": false,
                    "inactiveReason": "INSERTED_OFF",
                    "reason": null,
                    "fields": []
                }]
            }}})
            .to_string(),
        ],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "iac apply failed\nstdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(request_body(&requests[2]).contains("featureFlagEntries"));
    assert!(stdout.contains("Applied: FeatureFlags / field-flags"));
    assert!(stdout.contains("FeatureFlags entries (1):"), "{stdout}");
    assert!(
        stdout.contains("CREATED             feature.field.smoke OFF (INSERTED_OFF)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Note: 1 declared flag is OFF after this apply."),
        "{stdout}"
    );
}

// An older tachyon-api rejects the unknown field while validating the
// document, before executing anything, so the CLI applies again without it
// instead of failing the apply.
#[test]
fn iac_apply_falls_back_when_server_lacks_feature_flag_entries() {
    let tmp = TempDir::new().unwrap();
    let manifest_path = write_feature_flags_manifest(tmp.path());
    let (output, requests) = run_iac_apply_with(
        &manifest_path,
        tmp.path(),
        vec![
            history_response(None),
            r#"{"data":{"saveManifest":{"kind":"FeatureFlags"}}}"#.to_string(),
            json!({"data": null, "errors": [{
                "message": "Unknown field \"featureFlagEntries\" on type \"ApplyManifestResult\"."
            }]})
            .to_string(),
            r#"{"data":{"applyManifest":{"success":true,"serviceAccountsCreated":0,"serviceAccountsModified":0,"providersApplied":[],"seedDataTables":[]}}}"#.to_string(),
        ],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "iac apply failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(request_body(&requests[2]).contains("featureFlagEntries"));
    assert!(!request_body(&requests[3]).contains("featureFlagEntries"));
    assert!(
        stderr.contains("does not report FeatureFlags entries"),
        "{stderr}"
    );
    assert!(stdout.contains("Applied: FeatureFlags / field-flags"));
    assert!(!stdout.contains("FeatureFlags entries"), "{stdout}");
}

// Any other apply error is not retried.
#[test]
fn iac_apply_does_not_retry_other_feature_flag_errors() {
    let tmp = TempDir::new().unwrap();
    let manifest_path = write_feature_flags_manifest(tmp.path());
    let (output, _requests) = run_iac_apply_with(
        &manifest_path,
        tmp.path(),
        vec![
            history_response(None),
            r#"{"data":{"saveManifest":{"kind":"FeatureFlags"}}}"#.to_string(),
            json!({"data": null, "errors": [{
                "message": "FeatureFlags manifest rejected 1 entry; the apply stopped before applying any resource:\n- field-flags/feature.field.smoke: UNSUPPORTED (UNSUPPORTED_STRATEGY_REJECTED): ..."
            }]})
            .to_string(),
        ],
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("UNSUPPORTED_STRATEGY_REJECTED"), "{stderr}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Applied:"));
}

// Other kinds keep the query every server understands.
#[test]
fn iac_apply_other_kinds_do_not_select_feature_flag_entries() {
    let tmp = TempDir::new().unwrap();
    let manifest_path = tmp.path().join("tachyon.json");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&json!({
            "apiVersion": "apps.tachy.one/v1alpha",
            "kind": "CloudApp",
            "metadata": { "name": "fieldadmin" },
            "spec": { "envVars": [] }
        }))
        .unwrap(),
    )
    .unwrap();
    let (output, requests) = run_iac_apply_with(
        &manifest_path,
        tmp.path(),
        vec![
            history_response(Some(7)),
            r#"{"data":{"saveManifest":{"kind":"CloudApp"}}}"#.to_string(),
            r#"{"data":{"applyManifest":{"success":true,"serviceAccountsCreated":0,"serviceAccountsModified":0,"providersApplied":[],"seedDataTables":[]}}}"#.to_string(),
        ],
    );
    assert!(output.status.success());
    assert!(request_body(&requests[2]).contains("applyManifest"));
    assert!(!request_body(&requests[2]).contains("featureFlagEntries"));
}

const NOTICE: &str =
    "CloudApp 'fieldadmin': it subscribes to 'shpo', but this tenant has no app of that name yet.";

fn write_subscribing_app(dir: &Path) -> std::path::PathBuf {
    let manifest_path = dir.join("tachyon.json");
    fs::write(
        &manifest_path,
        json!({
            "apiVersion": "apps.tachy.one/v1alpha",
            "kind": "CloudApp",
            "metadata": { "name": "fieldadmin" },
            "spec": { "subscriptions": ["shpo/order.placed"] }
        })
        .to_string(),
    )
    .unwrap();
    manifest_path
}

#[test]
fn iac_apply_prints_each_notice() {
    let tmp = TempDir::new().unwrap();
    let manifest_path = write_subscribing_app(tmp.path());
    let (output, requests) = run_iac_apply_with(
        &manifest_path,
        tmp.path(),
        vec![
            history_response(None),
            r#"{"data":{"saveManifest":{"kind":"CloudApp"}}}"#.to_string(),
            json!({"data": {"applyManifest": {
                "success": true,
                "notices": [NOTICE, "Second."],
            }}})
            .to_string(),
        ],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(request_body(&requests[2]).contains("notices"));
    assert!(
        stdout.contains(&format!("\nNotice: {NOTICE}\nNotice: Second.\n")),
        "{stdout}"
    );
}

// The server rejects an unknown field before it applies anything.
#[test]
fn iac_apply_works_with_a_server_without_notices() {
    let tmp = TempDir::new().unwrap();
    let manifest_path = write_subscribing_app(tmp.path());
    let (output, requests) = run_iac_apply_with(
        &manifest_path,
        tmp.path(),
        vec![
            history_response(None),
            r#"{"data":{"saveManifest":{"kind":"CloudApp"}}}"#.to_string(),
            json!({"data": null, "errors": [{
                "message": "Unknown field \"notices\" on type \"ApplyManifestResult\"."
            }]})
            .to_string(),
            r#"{"data":{"applyManifest":{"success":true}}}"#.to_string(),
        ],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(!request_body(&requests[3]).contains("notices"));
    assert!(!stdout.contains("Notice:"), "{stdout}");
}
