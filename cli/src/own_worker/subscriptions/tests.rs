use super::*;
use std::os::unix::fs::PermissionsExt;

const ACCOUNT: &str = "person@example.com";

/// A machine whose `codex` and `agy` are these scripts.
fn machine(codex: Option<&str>, agy: Option<&str>) -> (tempfile::TempDir, Arc<Settings>) {
    let root = tempfile::tempdir().unwrap();
    let tool = |name: &str, body: Option<&str>| {
        let path = root.path().join(name);
        if let Some(body) = body {
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    };
    let home = root.path().to_path_buf();
    let settings = Settings {
        key_programs: vec![],
        worker_id: "own-mac".into(),
        repositories: vec![],
        any_repository: false,
        parallel: 1,
        model: models::PiModel::default(),
        timeout: Duration::from_secs(60),
        keep: Duration::from_secs(60),
        root: home.join("state"),
        places: sandbox::Places {
            cargo_home: home.join(".cargo"),
            pi_home: home.join(".pi-rs"),
            uses_pi: true,
            private: vec![],
            extra: vec![],
            home,
        },
        git_base: GITHUB.into(),
        author: (String::new(), String::new()),
        sandbox: "sandbox".into(),
        pi: "pi".into(),
        gh: "gh".into(),
        codex: tool("codex", codex),
        claude: "claude".into(),
        agy: tool("agy", agy),
    };
    (root, Arc::new(settings))
}

/// Answers as `codex app-server` does, with a notification in between.
fn codex(limits: &str) -> String {
    format!(
        r#"[ "$1" = app-server ] || exit 1
read -r line; case "$line" in *initialize*) ;; *) exit 1;; esac
echo '{{"id":1,"result":{{"userAgent":"codex"}}}}'
read -r line; case "$line" in *initialized*) ;; *) exit 1;; esac
read -r line; case "$line" in *account/rateLimits/read*) ;; *) exit 1;; esac
echo '{{"method":"account/updated","params":{{"email":"{ACCOUNT}"}}}}'
echo '{{"id":2,{limits}}}'
cat > /dev/null"#
    )
}

const AGY: &str = r#"[ "$*" = "usage --json" ] || exit 1
cat <<'JSON'
{"status":"SUCCESS","response":"person@example.com","command":{"name":"usage","data":{"groups":[
 {"name":"Gemini","description":"d","buckets":[
  {"id":"a","name":"n","window":"weekly","remaining_fraction":0.9840272,"reset_time":"2027-01-08T01:37:00Z","description":"d"},
  {"id":"b","name":"n","window":"5h","remaining_fraction":0.5,"reset_time":"2027-01-01T06:37:00Z"}]},
 {"name":"Others","description":"d","buckets":[
  {"id":"c","name":"n","window":"monthly","remaining_fraction":1}]}]}}}
JSON"#;

async fn seen(settings: &Settings) -> Value {
    let mut read = json!(read(settings, &[]).await);
    for balance in read.as_array_mut().unwrap() {
        let at = balance.as_object_mut().unwrap().remove("checked_at");
        chrono::DateTime::parse_from_rfc3339(at.unwrap().as_str().unwrap()).unwrap();
    }
    read
}

#[tokio::test]
async fn both_services_are_told_as_what_remains_and_nothing_else() {
    let codex = codex(
        r#""result":{"rateLimits":{"planType":"pro","primary":{"usedPercent":13,"windowDurationMins":10080,"resetsAt":1799371620},"secondary":null}}"#,
    );
    let (_root, settings) = machine(Some(&codex), Some(AGY));
    assert_eq!(
        seen(&settings).await,
        json!([
            { "service": "chatgpt", "limits": [{
                "window_minutes": 10080,
                "remaining_percent": 87.0,
                "resets_at": "2027-01-08T01:27:00+00:00",
            }]},
            { "service": "google_ai", "limits": [
                { "group": "Gemini", "window_minutes": 10080, "remaining_percent": 98.4,
                  "resets_at": "2027-01-08T01:37:00+00:00" },
                { "group": "Gemini", "window_minutes": 300, "remaining_percent": 50.0,
                  "resets_at": "2027-01-01T06:37:00+00:00" },
                { "group": "Others", "remaining_percent": 100.0 },
            ]},
        ])
    );
}

#[tokio::test]
async fn a_tool_that_does_not_say_is_unknown_and_a_missing_one_is_left_out() {
    let refused = codex(r#""error":{"code":-32600,"message":"sign in"}"#);
    for broken in [refused.as_str(), "exit 1", "echo not-json"] {
        let (_root, settings) = machine(Some(broken), None);
        assert_eq!(
            seen(&settings).await,
            json!([{ "service": "chatgpt", "limits": [] }]),
            "{broken}"
        );
    }
    for broken in ["exit 1", "echo '{}'", "echo not-json"] {
        let (_root, settings) = machine(None, Some(broken));
        assert_eq!(
            seen(&settings).await,
            json!([{ "service": "google_ai", "limits": [] }]),
            "{broken}"
        );
    }
}

#[tokio::test]
async fn a_failed_reading_keeps_the_numbers_from_before_with_their_time() {
    let (root, settings) = machine(None, Some(AGY));
    let before = read(&settings, &[]).await;
    assert!(!before[0].limits.is_empty());

    fs::write(root.path().join("agy"), "#!/bin/sh\nexit 1\n").unwrap();
    assert_eq!(read(&settings, &before).await, before);

    fs::remove_file(root.path().join("agy")).unwrap();
    assert_eq!(read(&settings, &before).await, vec![]);
}

#[tokio::test]
async fn nothing_is_read_until_the_cloud_asks_and_it_is_forgotten_when_it_stops() {
    let (root, settings) = machine(None, Some(&format!("echo >> \"$0.ran\"\n{AGY}")));
    let ran = root.path().join("agy.ran");
    let mut watch = Watch::default();
    watch.follow(false, &settings);
    assert_eq!(watch.latest(), None);
    assert!(!ran.exists());

    watch.follow(true, &settings);
    for _ in 0..200 {
        if watch.latest().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(watch.latest().unwrap().len(), 1);

    // Asked again at every heartbeat, but not due yet.
    watch.follow(true, &settings);
    assert!(watch.reading.is_empty());
    assert_eq!(fs::read_to_string(&ran).unwrap().lines().count(), 1);

    watch.follow(false, &settings);
    assert_eq!(watch.latest(), None);
}
