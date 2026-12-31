use super::*;
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

const TOKEN: &str = "codex-refresh-token-0123456789abcdef";

/// A GitHub stand-in: a bare repository on disk, and scripts for the
/// container and for `gh`.
struct Host {
    root: TempDir,
    settings: Settings,
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

async fn run_git(dir: &Path, args: &[&str]) -> String {
    output(
        git()
            .current_dir(dir)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args),
    )
    .await
    .unwrap()
}

impl Host {
    /// `codex` is what the container does, run in its workspace.
    async fn new(codex: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        let seed = at("seed");
        fs::create_dir_all(&seed).unwrap();
        run_git(&seed, &["init", "--quiet", "-b", "trunk"]).await;
        fs::write(seed.join("README.md"), "hello\n").unwrap();
        run_git(&seed, &["add", "."]).await;
        run_git(&seed, &["commit", "--quiet", "-m", "first"]).await;
        fs::create_dir_all(at("github/acme")).unwrap();
        run_git(
            root.path(),
            &["clone", "--quiet", "--bare", "seed", "github/acme/app.git"],
        )
        .await;

        fs::write(
            at("auth.json"),
            json!({ "tokens": { "refresh_token": TOKEN } }).to_string(),
        )
        .unwrap();
        let bin = at("docker");
        script(
            &bin,
            &format!(
                r#"[ "$1" = run ] || exit 0
printf '%s\n' "$@" > {root}/docker-args
for arg in "$@"; do
  case "$arg" in --volume=*:/workspace) work="${{arg#--volume=}}"; work="${{work%:/workspace}}";; esac
done
cat > {root}/prompt
cd "$work"
{codex}"#,
                root = root.path().display()
            ),
        );
        let gh = at("gh");
        script(
            &gh,
            &format!(
                "printf '%s\\n' \"$@\" > {root}/gh-args\necho https://github.com/acme/app/pull/7",
                root = root.path().display()
            ),
        );
        let settings = Settings {
            worker_id: "own-mac".into(),
            repositories: vec!["acme/app".into()],
            parallel: 2,
            image: "image".into(),
            memory: "4g".into(),
            cpus: None,
            timeout: Duration::from_secs(60),
            container_user: "501:20".into(),
            root: at("state"),
            codex_login: at("auth.json"),
            git_base: at("github").display().to_string(),
            docker: bin,
            gh,
        };
        fs::create_dir_all(settings.root.join("repositories")).unwrap();
        Self { root, settings }
    }

    async fn work(&self, job: &Job) -> Result<Done> {
        // The commit needs an author, which a real machine configures.
        env::set_var("EMAIL", "t@example.com");
        work(&self.settings, &Mutex::new(()), job).await
    }

    fn github(&self) -> PathBuf {
        self.root.path().join("github/acme/app.git")
    }

    async fn branches(&self) -> String {
        run_git(&self.github(), &["branch", "--format=%(refname:short)"]).await
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root.path().join(name)).unwrap()
    }
}

fn job() -> Job {
    serde_json::from_value(json!({
        "coding_job_id": "01JOB",
        "status": "running",
        "prompt": "Add a greeting\nin NEW.md",
        "metadata": { "repository": "Acme/App" },
    }))
    .unwrap()
}

const ANSWER: &str = r#"echo '{"type":"thread.started","thread_id":"t-1"}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"Done, @someone"}}'
echo '{"type":"turn.completed"}'"#;

#[tokio::test]
async fn a_change_becomes_a_branch_and_a_draft_pull_request() {
    let host = Host::new(&format!("echo hi > NEW.md\nrm README.md\n{ANSWER}")).await;
    let done = host.work(&job()).await.unwrap();

    assert_eq!(
        done.pr_url.as_deref(),
        Some("https://github.com/acme/app/pull/7")
    );
    assert_eq!(done.branch.as_deref(), Some("tachyon/01job"));
    assert_eq!(done.session_id.as_deref(), Some("t-1"));
    assert_eq!(host.branches().await, "tachyon/01job\ntrunk\n");
    let files = run_git(&host.github(), &["ls-tree", "--name-only", "tachyon/01job"]).await;
    assert_eq!(files, "NEW.md\n");
    assert_eq!(host.read("prompt"), "Add a greeting\nin NEW.md");
    let gh = host.read("gh-args");
    assert!(gh.contains("--draft\n") && gh.contains("--base\ntrunk\n"));
    assert!(gh.contains("--title\nAdd a greeting\n"));
    let body = fs::read_to_string(host.settings.job_dir("01JOB").join("pull-request.md")).unwrap();
    assert!(!body.contains("@someone"), "nobody is notified: {body}");
}

#[tokio::test]
async fn no_change_opens_nothing() {
    let host = Host::new(ANSWER).await;
    let done = host.work(&job()).await.unwrap();
    assert_eq!((done.pr_url, done.branch), (None, None));
    assert_eq!(done.answer, "Done, @someone");
    assert_eq!(host.branches().await, "trunk\n");
}

#[tokio::test]
async fn the_host_never_runs_what_the_container_put_in_git() {
    let host = Host::new(&format!(
        r#"evil="$PWD/../../../../evil"
printf '#!/bin/sh\ntouch %s\n' "$evil" > .git/hooks/pre-commit
cp .git/hooks/pre-commit .git/hooks/pre-push
cp .git/hooks/pre-commit run.sh
chmod +x .git/hooks/* run.sh
git config core.fsmonitor "$PWD/run.sh"
git config core.hooksPath "$PWD/.git/hooks"
git config filter.x.clean "$PWD/run.sh"
git config remote.origin.url /nowhere
echo '* filter=x' > .gitattributes
{ANSWER}"#
    ))
    .await;
    host.work(&job()).await.unwrap();
    assert!(!host.root.path().join("evil").exists());
    assert_eq!(host.branches().await, "tachyon/01job\ntrunk\n");
}

#[tokio::test]
async fn a_repository_inside_the_work_tree_is_not_published() {
    let host = Host::new(&format!(
        "mkdir sub && cd sub && git init --quiet && \
         git -c user.name=T -c user.email=t@example.com commit --quiet --allow-empty -m x\n{ANSWER}"
    ))
    .await;
    let error = host.work(&job()).await.unwrap_err().to_string();
    assert!(error.contains("sub"), "{error}");
    assert_eq!(host.branches().await, "trunk\n");
}

#[tokio::test]
async fn the_codex_login_never_leaves_the_machine() {
    let in_file = Host::new(&format!("echo 'x{TOKEN}' > notes.txt\n{ANSWER}")).await;
    let error = in_file.work(&job()).await.unwrap_err().to_string();
    assert!(error.contains("notes.txt") && !error.contains(TOKEN));
    assert_eq!(in_file.branches().await, "trunk\n");

    let in_answer = Host::new(&format!(
        r#"echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"{TOKEN}"}}}}'"#
    ))
    .await;
    let error = in_answer.work(&job()).await.unwrap_err().to_string();
    assert!(!error.contains(TOKEN));

    let in_failure = Host::new(&format!("echo '{TOKEN}' >&2; exit 1")).await;
    let error = in_failure.work(&job()).await.unwrap_err().to_string();
    assert_eq!(error, "Codex failed");
}

#[tokio::test]
async fn a_failed_turn_publishes_nothing() {
    let host = Host::new(
        r#"echo hi > NEW.md
echo '{"type":"turn.failed","error":{"message":"usage limit"}}'"#,
    )
    .await;
    let error = host.work(&job()).await.unwrap_err().to_string();
    assert_eq!(error, "Codex failed: usage limit");
    assert_eq!(host.branches().await, "trunk\n");
}

#[tokio::test]
async fn the_container_sees_only_the_job() {
    let host = Host::new(ANSWER).await;
    host.work(&job()).await.unwrap();
    let args = host.read("docker-args");
    let volumes: Vec<&str> = args
        .lines()
        .filter_map(|arg| arg.strip_prefix("--volume="))
        .collect();
    let dir = host.settings.job_dir("01JOB");
    assert_eq!(
        volumes,
        [
            format!("{}:/workspace", dir.join("work").display()),
            format!("{}:/codex-home", dir.join("codex-home").display()),
            format!(
                "{}:/codex-home/auth.json",
                host.settings.codex_login.display()
            ),
        ]
    );
    assert!(args.contains("--cap-drop=ALL\n") && args.contains("--user=501:20\n"));
    assert!(!args.contains("docker.sock") && !args.contains("privileged\n--privileged"));
}

#[tokio::test]
async fn only_listed_repositories_and_plain_jobs_are_taken() {
    let host = Host::new(ANSWER).await;
    let refused = |change: fn(&mut Job)| {
        let mut job = job();
        change(&mut job);
        admit(&host.settings, &job).is_err()
    };
    assert_eq!(admit(&host.settings, &job()).unwrap(), "acme/app");
    assert!(refused(
        |job| job.metadata = json!({ "repository": "acme/other" })
    ));
    assert!(refused(|job| job.metadata = Value::Null));
    assert!(refused(
        |job| job.container_execution = Some(json!({ "image": "x" }))
    ));
    assert!(refused(|job| {
        job.environment.insert("A".into(), "b".into());
    }));
    assert!(refused(|job| job.resume_session_id = Some("s".into())));
}

#[test]
fn repository_names_cannot_be_options_or_paths() {
    assert_eq!(
        parse_repository("Quantum-Box/tachyon-apps").unwrap(),
        "quantum-box/tachyon-apps"
    );
    for bad in [
        "app", "../app", "a/../b", "--x/y", "a/-b", "a/b/c", "a/", "a b/c",
    ] {
        assert!(parse_repository(bad).is_err(), "{bad}");
    }
}

#[test]
fn events_stay_within_what_the_api_takes() {
    let mut turn = Turn::default();
    for _ in 0..1000 {
        turn.read(
            &json!({ "type": "item.completed", "item": { "text": "x".repeat(2000) } }).to_string(),
        );
    }
    turn.read("not json");
    assert!(turn.events.len() <= EVENT_LIMIT && turn.bytes <= EVENT_BYTES);
    assert_eq!(clip("あい", 4), "あ…");
}

#[test]
fn the_launch_agent_repeats_the_command_and_escapes_it() {
    let args = RunArgs {
        repositories: vec!["acme/app".into(), "acme/web".into()],
        jobs: 3,
        image: "a&b".into(),
        memory: "8g".into(),
        cpus: Some("4".into()),
        timeout_minutes: 30,
        worker_id: Some("own-mac".into()),
    };
    let arguments = run_arguments(&args, "tn_1", "work");
    let plist = launch_agent(
        Path::new("/bin/tachyon"),
        &arguments,
        "/usr/bin",
        Path::new("/tmp/log"),
    );
    assert!(plist.contains("<string>a&amp;b</string>"));

    use clap::Parser;
    let line = std::iter::once("tachyon".to_string()).chain(arguments);
    assert!(crate::Cli::try_parse_from(line).is_ok());
}
