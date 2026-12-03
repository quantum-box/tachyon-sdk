use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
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
        .env_remove("TACHYON_CONFIG")
        .env_remove("TACHYON_PROFILE");
    cmd
}

fn start_coding_jobs_server() -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    start_coding_jobs_server_with_status("200 OK", None)
}

fn start_coding_jobs_server_with_status(
    status: &'static str,
    marker: Option<&'static str>,
) -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0_u8; 16384];
        let n = stream.read(&mut buf).unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        tx.send(req).unwrap();

        let body = r#"{"job":{"coding_job_id":"job_01testcodingjob","provider":"codex","status":"queued","prompt":"inspect","context_paths":[],"output_profile":null,"environment":{},"metadata":{},"executor":{"operator_id":"tn_test1234567890"},"use_worktree":false,"auto_merge":false,"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-01T00:00:00Z"}}"#;
        let mut body: Value = serde_json::from_str(body).unwrap();
        if let Some(marker) = marker {
            body["admission_contract"] = marker.into();
        }
        let body = body.to_string();
        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).unwrap();
    });
    (url, rx, handle)
}

fn start_unavailable_case_server(
    status: &'static str,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let mut deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut buf = [0_u8; 16384];
                    let n = stream.read(&mut buf).unwrap();
                    requests.push(String::from_utf8_lossy(&buf[..n]).to_string());
                    if status != "DROP" {
                        let response = format!(
                            "HTTP/1.1 {status}\r\nLocation: /v1/agent/coding-jobs\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        );
                        stream.write_all(response.as_bytes()).unwrap();
                    }
                    deadline = Instant::now() + Duration::from_millis(500);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept: {error}"),
            }
        }
        requests
    });
    (url, handle)
}

fn start_cloud_coding_server() -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0_u8; 32768];
        let n = stream.read(&mut buf).unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        tx.send(req).unwrap();

        let body = r#"{"coding_job_id":"job_01cloudcoding","job_run_id":"jr_01cloudcoding","worker_id":"kubernetes-jobrun","provider":"containerized_codex","execution_backend":"kubernetes_job_run","status":"queued"}"#;
        let response = format!(
            "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).unwrap();
    });
    (url, rx, handle)
}

fn request_json_body(request: &str) -> Value {
    let body = request.split("\r\n\r\n").nth(1).unwrap();
    serde_json::from_str(body).unwrap()
}

fn write_cloud_apps_manifest(tmp: &TempDir) {
    fs::create_dir_all(tmp.path().join("repos/tachyonfield")).unwrap();
    fs::write(
        tmp.path().join("tachyon.yml"),
        r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
metadata:
  name: workspace
  tenantId: tn_test1234567890
spec:
  apps:
    - name: fieldadmin
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
        defaultBranch: main
        localPath: repos/tachyonfield
    - name: fieldapi
      repository:
        url: https://github.com/quantum-box/tachyonfield
        owner: quantum-box
        name: tachyonfield
        defaultBranch: main
        localPath: repos/tachyonfield
    - name: otherapp
      repository:
        url: https://github.com/quantum-box/other
        owner: quantum-box
        name: other
        defaultBranch: main
        localPath: /opt/other
"#,
    )
    .unwrap();
}

fn expected_repo_cwd(tmp: &TempDir) -> String {
    fs::canonicalize(tmp.path().join("repos/tachyonfield"))
        .unwrap()
        .display()
        .to_string()
}

#[test]
fn coding_jobs_run_posts_cloud_coding_request() {
    let tmp = TempDir::new().unwrap();
    let (api_url, rx, handle) = start_cloud_coding_server();

    let output = isolated_command(tmp.path())
        .current_dir(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "ops",
            "coding-jobs",
            "run",
            "--repo",
            "https://github.com/quantum-box/tachyonfield.git",
            "--branch",
            "main",
            "--resume-coding-job-id",
            "job_01parentcodingjob",
            "--timeout-seconds",
            "900",
            "--sandbox",
            "workspace-write",
            "--prompt",
            "implement change",
            "--json",
        ])
        .output()
        .expect("run tachyon ops coding-jobs run");

    assert!(
        output.status.success(),
        "coding-jobs run failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    handle.join().unwrap();
    let req = rx.recv().unwrap();
    assert!(req.starts_with("POST /v1/agent/cloud-coding-jobs "));
    assert!(req.contains("authorization: Bearer test-token"));
    assert!(req.contains("x-operator-id: tn_test1234567890"));
    let body = request_json_body(&req);
    assert_eq!(body["prompt"], "implement change");
    assert_eq!(
        body["repository_url"],
        "https://github.com/quantum-box/tachyonfield.git"
    );
    assert_eq!(body["branch"], "main");
    assert_eq!(body["resume_coding_job_id"], "job_01parentcodingjob");
    assert_eq!(body["timeout_seconds"], 900);
    assert_eq!(body["sandbox"], "workspace-write");
    for operator_managed in [
        "metadata",
        "resources",
        "environment",
        "image",
        "model",
        "output_profile",
        "runner_pool_id",
        "worker_id",
        "github_token_secret",
        "codex_access_token_secret",
        "openai_api_key_secret",
        "git_push_branch",
        "git_commit_message",
    ] {
        assert!(body.get(operator_managed).is_none(), "{operator_managed}");
    }
}

#[test]
fn coding_jobs_run_supports_an_empty_workspace() {
    let tmp = TempDir::new().unwrap();
    let (api_url, rx, handle) = start_cloud_coding_server();

    let output = isolated_command(tmp.path())
        .current_dir(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "ops",
            "coding-jobs",
            "run",
            "--prompt",
            "implement change",
            "--json",
        ])
        .output()
        .expect("run tachyon ops coding-jobs run");

    assert!(output.status.success());
    handle.join().unwrap();
    let body = request_json_body(&rx.recv().unwrap());
    assert_eq!(body["prompt"], "implement change");
    assert!(body.get("repository_url").is_none());
    assert!(body.get("branch").is_none());
}

#[test]
fn coding_jobs_create_uses_repo_local_path_as_cwd() {
    let tmp = TempDir::new().unwrap();
    write_cloud_apps_manifest(&tmp);
    let (api_url, rx, handle) = start_coding_jobs_server();

    let output = isolated_command(tmp.path())
        .current_dir(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "ops",
            "coding-jobs",
            "create",
            "--provider",
            "codex",
            "--repo",
            "tachyonfield",
            "--prompt",
            "inspect",
            "--json",
        ])
        .output()
        .expect("run tachyon ops coding-jobs create");

    assert!(
        output.status.success(),
        "coding-jobs create failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    handle.join().unwrap();
    let req = rx.recv().unwrap();
    assert!(req.starts_with("POST /v1/agent/coding-jobs "));
    assert!(req.contains("authorization: Bearer test-token"));
    assert!(req.contains("x-operator-id: tn_test1234567890"));
    let body = request_json_body(&req);
    assert_eq!(body["provider"], "codex");
    assert_eq!(body["prompt"], "inspect");
    assert_eq!(body["metadata"]["cwd"], expected_repo_cwd(&tmp));
    assert_eq!(body["metadata"]["source"], "tachyon-cli");
    assert_eq!(body["metadata"]["codex_mode"], "app_server_ws");
    assert!(body.get("agent_session_id").is_none());
}

#[test]
fn coding_jobs_create_sends_case_only_to_versioned_route() {
    let tmp = TempDir::new().unwrap();
    let (api_url, rx, handle) =
        start_coding_jobs_server_with_status("202 Accepted", Some("verified-case-v1"));
    let output = isolated_command(tmp.path())
        .current_dir(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "ops",
            "coding-jobs",
            "create",
            "--provider",
            "codex",
            "--prompt",
            "inspect",
            "--agent-session-id",
            "as_owned",
            "--resume-session-id",
            "provider-thread",
            "--json",
        ])
        .output()
        .expect("run create");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    handle.join().unwrap();
    let request = rx.recv().unwrap();
    assert!(request.starts_with("POST /v1/agent/coding-jobs/verified-case-v1 "));
    assert!(request.contains("authorization: Bearer test-token"));
    assert!(request.contains("x-operator-id: tn_test1234567890"));
    let body = request_json_body(&request);
    assert_eq!(body["agent_session_id"], "as_owned");
    assert_eq!(body["resume_session_id"], "provider-thread");
}

#[test]
fn coding_jobs_create_never_falls_back_or_follows_redirect_for_case() {
    for status in [
        "404 Not Found",
        "405 Method Not Allowed",
        "307 Temporary Redirect",
        "308 Permanent Redirect",
        "401 Unauthorized",
        "503 Service Unavailable",
        "200 OK",
        "202 Accepted",
        "DROP",
    ] {
        let tmp = TempDir::new().unwrap();
        let (api_url, handle) = start_unavailable_case_server(status);
        let output = isolated_command(tmp.path())
            .current_dir(tmp.path())
            .env("TACHYON_API_URL", api_url)
            .args([
                "ops",
                "coding-jobs",
                "create",
                "--provider",
                "codex",
                "--prompt",
                "inspect",
                "--agent-session-id",
                "as_owned",
            ])
            .output()
            .expect("run create");
        assert!(!output.status.success(), "unexpected success for {status}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("check server state before retrying")
        );
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1, "unexpected replay for {status}");
        assert!(requests[0].starts_with("POST /v1/agent/coding-jobs/verified-case-v1 "));
    }
}

#[test]
fn coding_jobs_create_rejects_blank_case_before_sending() {
    let tmp = TempDir::new().unwrap();
    let output = isolated_command(tmp.path())
        .current_dir(tmp.path())
        .env("TACHYON_API_URL", "http://127.0.0.1:1")
        .args([
            "ops",
            "coding-jobs",
            "create",
            "--provider",
            "codex",
            "--prompt",
            "inspect",
            "--agent-session-id",
            "  ",
        ])
        .output()
        .expect("run create");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--agent-session-id must not be empty")
    );
}

#[test]
fn coding_jobs_case_401_does_not_refresh_a_login_profile_or_retry() {
    let tmp = TempDir::new().unwrap();
    for root in [
        tmp.path().join(".config"),
        tmp.path().join("Library/Application Support"),
    ] {
        let dir = root.join("tachyon/profiles");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("qx18.json"),
            r#"{"access_token":"fixture-access","refresh_token":"fixture-refresh","id_token":null,"expires_at":null,"token_type":"Bearer"}"#,
        )
        .unwrap();
    }
    let (api_url, handle) = start_unavailable_case_server("401 Unauthorized");
    let output = isolated_command(tmp.path())
        .current_dir(tmp.path())
        .env_remove("TACHYON_API_KEY")
        .env("TACHYON_PROFILE", "qx18")
        .env("TACHYON_API_URL", &api_url)
        .env("TACHYON_COGNITO_DOMAIN", &api_url)
        .args([
            "ops",
            "coding-jobs",
            "create",
            "--provider",
            "codex",
            "--prompt",
            "inspect",
            "--agent-session-id",
            "as_owned",
        ])
        .output()
        .expect("run create");
    assert!(!output.status.success());
    let requests = handle.join().unwrap();
    assert_eq!(requests.len(), 1, "must not call the refresh endpoint");
    assert!(requests[0].starts_with("POST /v1/agent/coding-jobs/verified-case-v1 "));
    assert!(requests[0].contains("authorization: Bearer fixture-access"));
}

#[test]
fn coding_jobs_create_requires_matching_case_admission_acknowledgement() {
    for marker in [None, Some("other-contract")] {
        let tmp = TempDir::new().unwrap();
        let (api_url, rx, handle) = start_coding_jobs_server_with_status("202 Accepted", marker);
        let output = isolated_command(tmp.path())
            .current_dir(tmp.path())
            .env("TACHYON_API_URL", api_url)
            .args([
                "ops",
                "coding-jobs",
                "create",
                "--provider",
                "codex",
                "--prompt",
                "inspect",
                "--agent-session-id",
                "as_owned",
            ])
            .output()
            .expect("run create");
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("check server state before retrying")
        );
        handle.join().unwrap();
        let request = rx.recv().unwrap();
        assert!(request.starts_with("POST /v1/agent/coding-jobs/verified-case-v1 "));
    }
}

#[test]
fn coding_jobs_create_uses_cloud_app_repo_local_path_as_cwd() {
    let tmp = TempDir::new().unwrap();
    write_cloud_apps_manifest(&tmp);
    let (api_url, rx, handle) = start_coding_jobs_server();

    let output = isolated_command(tmp.path())
        .current_dir(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "ops",
            "coding-jobs",
            "create",
            "--provider",
            "codex",
            "--cloud-app",
            "fieldadmin",
            "--prompt",
            "inspect",
            "--json",
        ])
        .output()
        .expect("run tachyon ops coding-jobs create");

    assert!(
        output.status.success(),
        "coding-jobs create failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    handle.join().unwrap();
    let req = rx.recv().unwrap();
    let body = request_json_body(&req);
    assert_eq!(body["metadata"]["cwd"], expected_repo_cwd(&tmp));
}

#[test]
fn coding_jobs_create_rejects_multiple_cwd_selectors() {
    let tmp = TempDir::new().unwrap();
    write_cloud_apps_manifest(&tmp);

    for args in [
        vec!["--cwd", "/tmp/repo", "--repo", "tachyonfield"],
        vec!["--cwd", "/tmp/repo", "--cloud-app", "fieldadmin"],
        vec!["--repo", "tachyonfield", "--cloud-app", "fieldadmin"],
    ] {
        let mut command_args = vec!["ops", "coding-jobs", "create", "--provider", "codex"];
        command_args.extend(args);
        command_args.extend(["--prompt", "inspect"]);

        let output = isolated_command(tmp.path())
            .current_dir(tmp.path())
            .args(command_args)
            .output()
            .expect("run tachyon ops coding-jobs create");

        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("--cwd, --repo, and --cloud-app are mutually exclusive"));
    }
}

#[test]
fn coding_jobs_create_reports_unknown_repo() {
    let tmp = TempDir::new().unwrap();
    write_cloud_apps_manifest(&tmp);

    let output = isolated_command(tmp.path())
        .current_dir(tmp.path())
        .args([
            "ops",
            "coding-jobs",
            "create",
            "--provider",
            "codex",
            "--repo",
            "missing",
            "--prompt",
            "inspect",
        ])
        .output()
        .expect("run tachyon ops coding-jobs create");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown repo 'missing'"));
    assert!(stderr.contains("Available repos: other, tachyonfield"));
}

#[test]
fn coding_jobs_create_reports_unknown_cloud_app() {
    let tmp = TempDir::new().unwrap();
    write_cloud_apps_manifest(&tmp);

    let output = isolated_command(tmp.path())
        .current_dir(tmp.path())
        .args([
            "ops",
            "coding-jobs",
            "create",
            "--provider",
            "codex",
            "--cloud-app",
            "missing",
            "--prompt",
            "inspect",
        ])
        .output()
        .expect("run tachyon ops coding-jobs create");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown cloud app 'missing'"));
    assert!(stderr.contains("Available cloud apps: fieldadmin, fieldapi, otherapp"));
}
