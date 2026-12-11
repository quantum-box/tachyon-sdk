//! `tachyon compute apps apply` lists the tenant's apps the manifest no
//! longer declares, and deletes them only with `--prune` plus a
//! confirmation.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use tempfile::TempDir;

const TENANT_ID: &str = "tn_test1234567890";
const KEPT_ID: &str = "app_kept000000000000000000";
const GONE_ID: &str = "app_gone000000000000000000";

const MANIFEST: &str = r#"
apiVersion: apps.tachy.one/v1alpha
kind: CloudApps
spec:
  apps:
    - name: kept
      repository:
        url: https://github.com/example/kept
        owner: example
        name: kept
"#;

#[derive(Clone, Copy)]
enum DeleteOutcome {
    Ok,
    PagesTooManyDeployments,
}

struct MockApi {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

fn start_api(delete: DeleteOutcome) -> MockApi {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            handle(stream, delete, &seen);
        }
    });
    MockApi { url, requests }
}

fn handle(mut stream: TcpStream, delete: DeleteOutcome, seen: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body).unwrap();

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    seen.lock().unwrap().push(format!("{method} {path}"));

    let kept = format!(
        r#"{{"id":"{KEPT_ID}","name":"kept","repository_url":"https://github.com/example/kept","repository_owner":"example","repository_name":"kept"}}"#
    );
    let (status, body) = match (method.as_str(), path.as_str()) {
        ("GET", "/v1/build-runner-backends") => (
            "200 OK",
            r#"{"default_backend":null,"backends":[]}"#.to_string(),
        ),
        ("GET", "/v1/compute/apps") => (
            "200 OK",
            format!(
                r#"{{"apps":[{kept},{{"id":"{GONE_ID}","name":"old-help","framework":"nextjs","deployment_target":"cloudflare_pages"}}]}}"#
            ),
        ),
        ("DELETE", p) if p == format!("/v1/compute/apps/{GONE_ID}") => match delete {
            DeleteOutcome::Ok => ("204 No Content", String::new()),
            DeleteOutcome::PagesTooManyDeployments => (
                "503 Service Unavailable",
                r#"{"error":"Pages project old-help cleanup failed: Cloudflare API error 8000076: Your project has too many deployments to be deleted"}"#
                    .to_string(),
            ),
        },
        ("PATCH", _) => ("200 OK", kept),
        ("GET", p) if p.starts_with(&format!("/v1/compute/apps/{KEPT_ID}/env")) => {
            ("200 OK", r#"{"env_vars":[],"envVars":[]}"#.to_string())
        }
        _ => ("200 OK", "{}".to_string()),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn apply(home: &Path, api: &MockApi, extra: &[&str]) -> Output {
    let manifest = home.join("tachyon.yml");
    std::fs::write(&manifest, MANIFEST).unwrap();
    Command::new(env!("CARGO_BIN_EXE_tachyon"))
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("TACHYON_TENANT_ID", TENANT_ID)
        .env("TACHYON_API_KEY", "test-token")
        .env("TACHYON_API_URL", &api.url)
        .env_remove("TACHYON_CONFIG")
        .env_remove("TACHYON_PROFILE")
        .args(["compute", "apps", "apply", "-f"])
        .arg(&manifest)
        .args(extra)
        // A test run is never a terminal: this is the CI case.
        .stdin(Stdio::null())
        .output()
        .expect("run tachyon compute apps apply")
}

fn deletes(api: &MockApi) -> Vec<String> {
    api.requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.starts_with("DELETE "))
        .cloned()
        .collect()
}

fn text(output: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn apply_lists_undeclared_apps_without_deleting_them() {
    let tmp = TempDir::new().unwrap();
    let api = start_api(DeleteOutcome::Ok);

    let output = apply(tmp.path(), &api, &[]);

    assert!(output.status.success(), "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("To delete (in this tenant, not in"),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "old-help ({GONE_ID})  kind=cloudflare_pages/nextjs"
        )),
        "{stdout}"
    );
    assert!(stdout.contains("re-run with --prune"), "{stdout}");
    assert!(
        !stdout.contains("- kept ("),
        "declared app listed:\n{stdout}"
    );
    assert!(deletes(&api).is_empty());
}

#[test]
fn prune_refuses_in_a_non_interactive_run_before_changing_anything() {
    let tmp = TempDir::new().unwrap();
    let api = start_api(DeleteOutcome::Ok);

    let output = apply(tmp.path(), &api, &["--prune"]);

    assert!(!output.status.success(), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("refusing without confirmation"), "{stderr}");
    assert!(stderr.contains("old-help"), "{stderr}");
    let requests = api.requests.lock().unwrap().clone();
    assert!(
        requests.iter().all(|request| request.starts_with("GET ")),
        "mutated before refusing: {requests:?}"
    );
}

#[test]
fn prune_dry_run_deletes_nothing() {
    let tmp = TempDir::new().unwrap();
    let api = start_api(DeleteOutcome::Ok);

    let output = apply(
        tmp.path(),
        &api,
        &["--prune", "--auto-approve", "--dry-run"],
    );

    assert!(output.status.success(), "{}", text(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("re-run without --dry-run"));
    assert!(deletes(&api).is_empty());
}

#[test]
fn prune_with_auto_approve_deletes_only_undeclared_apps() {
    let tmp = TempDir::new().unwrap();
    let api = start_api(DeleteOutcome::Ok);

    let output = apply(tmp.path(), &api, &["--prune", "--auto-approve"]);

    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(
        deletes(&api),
        vec![format!("DELETE /v1/compute/apps/{GONE_ID}")]
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("DELETED old-help ({GONE_ID})")),
        "{stdout}"
    );
}

#[test]
fn prune_failure_names_what_is_left_and_how_to_finish() {
    let tmp = TempDir::new().unwrap();
    let api = start_api(DeleteOutcome::PagesTooManyDeployments);

    let output = apply(tmp.path(), &api, &["--prune", "--auto-approve"]);

    assert!(!output.status.success(), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("tachyon compute apps delete {GONE_ID}")),
        "{stderr}"
    );
    assert!(
        stderr.contains("wrangler pages deployment delete <deployment-id> --project-name old-help"),
        "{stderr}"
    );
}

#[test]
fn prune_cannot_be_combined_with_a_single_app() {
    let tmp = TempDir::new().unwrap();
    let api = start_api(DeleteOutcome::Ok);

    let output = apply(tmp.path(), &api, &["--prune", "--app", "kept"]);

    assert!(!output.status.success());
    assert!(api.requests.lock().unwrap().is_empty());
}

#[test]
fn auto_approve_requires_prune() {
    let tmp = TempDir::new().unwrap();
    let api = start_api(DeleteOutcome::Ok);

    let output = apply(tmp.path(), &api, &["--auto-approve"]);

    assert!(!output.status.success());
    assert!(api.requests.lock().unwrap().is_empty());
}
