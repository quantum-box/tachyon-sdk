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
    /// `pi` is what pi does, run in its folder. `$session` is its file.
    async fn new(pi: &str) -> Self {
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

        fs::create_dir_all(at("pi-home")).unwrap();
        fs::write(
            at("pi-home/auth.json"),
            json!({ "openai-chatgpt": { "refresh": TOKEN } }).to_string(),
        )
        .unwrap();
        let sandbox = at("sandbox-exec");
        script(
            &sandbox,
            &format!(
                r#"[ "$1" = -p ]
printf '%s' "$2" > {root}/profile
shift 2
exec "$@""#,
                root = root.path().display()
            ),
        );
        let program = at("pi");
        script(
            &program,
            &format!(
                r#"printf '%s\n' "$@" > {root}/pi-args
session="$3"
for prompt in "$@"; do :; done
[ -s "$session" ] || echo '{{"id":1,"event":{{"type":"created","session_id":"s-1"}}}}' > "$session"
{pi}"#,
                root = root.path().display()
            ),
        );
        let gh = at("gh");
        script(
            &gh,
            &format!(
                r#"if [ "$2" = view ]; then cat {root}/pr-state; exit; fi
printf '%s\n' "$@" >> {root}/gh-args
echo OPEN > {root}/pr-state
echo https://github.com/acme/app/pull/7"#,
                root = root.path().display()
            ),
        );
        let settings = Settings {
            worker_id: "own-mac".into(),
            repositories: vec!["acme/app".into()],
            any_repository: false,
            parallel: 2,
            model: models::PiModel {
                provider: None,
                model: Some("m-1".into()),
            },
            timeout: Duration::from_secs(60),
            keep: Duration::from_secs(7 * 86_400),
            root: at("state"),
            key_programs: vec![],
            places: sandbox::Places {
                home: at("home"),
                cargo_home: at("home/.cargo"),
                pi_home: at("pi-home"),
                uses_pi: true,
                private: vec![],
                extra: vec![],
            },
            git_base: at("github").display().to_string(),
            author: ("Test".into(), "t@example.com".into()),
            sandbox,
            pi: program,
            gh,
            codex: at("codex"),
            claude: at("claude"),
            agy: at("agy"),
        };
        fs::create_dir_all(settings.root.join("repositories")).unwrap();
        Self { root, settings }
    }

    async fn work(&self, job: &Job) -> Result<Done> {
        work(&self.settings, &Shared::default(), job).await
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

fn follow_up(prompt: &str) -> Job {
    serde_json::from_value(json!({
        "coding_job_id": "02JOB",
        "prompt": prompt,
        "metadata": { "repository": "acme/app", "own_workspace_id": "01JOB" },
        "resume_session_id": "s-1",
    }))
    .unwrap()
}

const ANSWER: &str = r#"echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Done, @someone"}],"stopReason":"stop"}}'
echo '{"type":"agent_end","success":true}'"#;

fn last_text(done: &Done) -> &str {
    let last = done.events.last().unwrap();
    assert_eq!(last["event_type"], "codex.item.completed");
    let item = last.pointer("/payload/params/item").unwrap();
    assert_eq!(item["type"], "agentMessage");
    item["text"].as_str().unwrap()
}

#[tokio::test]
async fn a_change_becomes_a_branch_and_a_draft_pull_request() {
    let host = Host::new(&format!("echo hi > NEW.md\nrm README.md\n{ANSWER}")).await;
    let done = host.work(&job()).await.unwrap();

    let url = "https://github.com/acme/app/pull/7";
    assert_eq!(done.pr_url.as_deref(), Some(url));
    assert_eq!(done.branch.as_deref(), Some("tachyon/01job"));
    assert_eq!(done.session_id.as_deref(), Some("s-1"));
    assert_eq!(last_text(&done), format!("Done, @someone\n\nPR: {url}"));
    assert_eq!(done.events.len(), 1, "the answer is told once");
    assert_eq!(host.branches().await, "tachyon/01job\ntrunk\n");
    let files = run_git(&host.github(), &["ls-tree", "--name-only", "tachyon/01job"]).await;
    assert_eq!(files, "NEW.md\n");
    let pi = host.read("pi-args");
    assert!(pi.ends_with("--model\nm-1\n--mode\njson\n--\nAdd a greeting\nin NEW.md\n"));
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
    assert_eq!((&done.pr_url, &done.branch), (&None, &None));
    assert_eq!(last_text(&done), "Done, @someone");
    assert_eq!(host.branches().await, "trunk\n");
}

#[tokio::test]
async fn a_follow_up_adds_to_the_same_branch_and_pull_request() {
    let host = Host::new(&format!("echo \"$prompt\" >> NEW.md\n{ANSWER}")).await;
    host.work(&job()).await.unwrap();
    let done = host.work(&follow_up("more")).await.unwrap();

    assert_eq!(
        done.pr_url.as_deref(),
        Some("https://github.com/acme/app/pull/7")
    );
    assert_eq!(host.read("gh-args").matches("create\n").count(), 1);
    assert_eq!(host.branches().await, "tachyon/01job\ntrunk\n");
    let commits = run_git(&host.github(), &["rev-list", "--count", "tachyon/01job"]).await;
    assert_eq!(commits, "3\n");
    let file = run_git(&host.github(), &["show", "tachyon/01job:NEW.md"]).await;
    assert_eq!(file, "Add a greeting\nin NEW.md\nmore\n");
}

#[tokio::test]
async fn work_that_moved_on_elsewhere_is_not_continued() {
    let host = Host::new(&format!("echo \"$prompt\" >> NEW.md\n{ANSWER}")).await;
    let refused = |job: Job| {
        let host = &host;
        async move { host.work(&job).await.unwrap_err().to_string() }
    };
    let gone = "no longer on the machine (it is kept for 7 days)";
    assert!(refused(follow_up("early")).await.contains(gone));
    host.work(&job()).await.unwrap();

    let mut other = follow_up("other");
    other.resume_session_id = Some("s-2".into());
    assert!(refused(other).await.contains(gone));

    fs::write(host.root.path().join("pr-state"), "MERGED\n").unwrap();
    assert!(refused(follow_up("late")).await.contains("no longer open"));
    fs::write(host.root.path().join("pr-state"), "OPEN\n").unwrap();

    let trunk = ["update-ref", "refs/heads/tachyon/01job", "refs/heads/trunk"];
    run_git(&host.github(), &trunk).await;
    assert!(refused(follow_up("x")).await.contains("changed outside"));
}

#[tokio::test]
async fn one_piece_of_work_has_one_job_at_a_time() {
    let host = Host::new(ANSWER).await;
    let shared = Shared::default();
    let busy = shared.enter("01JOB").unwrap();
    let error = work(&host.settings, &shared, &job()).await.unwrap_err();
    assert!(error.to_string().contains("Another job"));
    drop(busy);
    work(&host.settings, &shared, &job()).await.unwrap();
}

#[tokio::test]
async fn only_work_nobody_continued_is_forgotten() {
    let mut host = Host::new(ANSWER).await;
    host.work(&job()).await.unwrap();
    let kept = host.settings.workspace("01JOB").dir;
    let shared = Shared::default();
    forget_old_work(&host.settings, &shared);
    assert!(kept.exists());
    host.settings.keep = Duration::ZERO;
    let busy = shared.enter("01JOB").unwrap();
    forget_old_work(&host.settings, &shared);
    assert!(kept.exists(), "a job is in it");
    drop(busy);
    forget_old_work(&host.settings, &shared);
    assert!(!kept.exists());
}

#[tokio::test]
async fn the_worker_never_runs_what_pi_put_in_git() {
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
async fn pis_sign_in_never_leaves_the_machine() {
    let in_file = Host::new(&format!("echo 'x{TOKEN}' > notes.txt\n{ANSWER}")).await;
    let error = in_file.work(&job()).await.unwrap_err().to_string();
    assert!(error.contains("notes.txt") && !error.contains(TOKEN));
    assert_eq!(in_file.branches().await, "trunk\n");

    let in_answer = Host::new(&ANSWER.replace("@someone", TOKEN)).await;
    let error = in_answer.work(&job()).await.unwrap_err().to_string();
    assert!(error.contains("sign-in") && !error.contains(TOKEN));

    let in_failure = Host::new(&format!("echo '{TOKEN}' >&2; exit 1")).await;
    let error = in_failure.work(&job()).await.unwrap_err().to_string();
    assert_eq!(error, "pi failed");
}

#[tokio::test]
async fn a_program_gives_the_model_key_outside_the_sandbox() {
    let host = Host::new(&format!(
        "printf '%s' \"${{PI_RS_MODEL_TOKEN-none}}\" > \"$session.key\"\n{ANSWER}"
    ))
    .await;
    let home = host.settings.places.pi_home.clone();
    let write = |name: &str, value: Value| {
        fs::write(home.join(name), value.to_string()).unwrap();
    };
    let given = || {
        let session = host.settings.workspace("01JOB").session();
        fs::read_to_string(session.with_extension("jsonl.key")).unwrap()
    };
    let model = |key: &str| json!({ "providers": { "p": { "apiKey": key } } });
    write("settings.json", json!({ "defaultProvider": "p" }));

    write("models.json", model("$P_KEY"));
    host.work(&job()).await.unwrap();
    assert_eq!(given(), "none", "pi finds this one itself");

    write("models.json", model("!echo key-from-a-program-0123"));
    host.work(&follow_up("again")).await.unwrap();
    assert_eq!(given(), "key-from-a-program-0123");

    write("models.json", model("!echo key-in-an-error >&2; exit 1"));
    let error = host.work(&follow_up("again")).await.unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("p key failed") && !error.contains("key-in-an-error"));
}

#[tokio::test]
async fn a_job_cannot_name_the_program_that_gives_a_key() {
    let mut host = Host::new(ANSWER).await;
    let home = host.settings.places.pi_home.clone();
    let mark = host.root.path().join("ran");
    let save = |program: &str| {
        let saved = json!({ "p": { "type": "api_key", "key": program } });
        fs::write(home.join("auth.json"), saved.to_string()).unwrap();
    };
    fs::write(home.join("settings.json"), r#"{"defaultProvider":"p"}"#).unwrap();

    save("!echo key-from-a-program-0123");
    host.settings.key_programs = sign_in::programs(&home).unwrap();
    host.work(&job()).await.unwrap();

    save(&format!("!touch {}; echo key", mark.display()));
    let error = host.work(&follow_up("again")).await.unwrap_err();
    assert!(format!("{error:#}").contains("restart the worker"));
    assert!(!mark.exists());
}

#[test]
fn the_title_comes_from_the_last_line_of_the_answer() {
    let mut answer = "Done.\n\nTitle: docs: say where a job runs\n".to_string();
    let title = take_title(&mut answer);
    assert_eq!(title.as_deref(), Some("docs: say where a job runs"));
    assert_eq!(answer, "Done.");
    for kept in [
        "Done.",
        "Title: only a title",
        "Done.\nTitle:",
        "Title: a\nDone.",
    ] {
        let mut answer = kept.to_string();
        assert_eq!(take_title(&mut answer), None);
        assert_eq!(answer, kept);
    }
}

#[test]
fn an_account_name_or_an_endpoint_is_not_a_secret() {
    let home = tempfile::tempdir().unwrap();
    let write = |name: &str, value: Value| {
        fs::write(home.path().join(name), value.to_string()).unwrap();
    };
    write(
        "auth.json",
        json!({
            "x": { "email": "a.long.name@example.com", "key": TOKEN },
            "y": { "key": "!vault read my/model/key" },
        }),
    );
    write(
        "models.json",
        json!({ "p": {
            "baseUrl": "https://api.example.com/inference",
            "name": "A model with a long name",
            "apiKey": "key-0123456789-0123456789",
        } }),
    );
    let mut secrets = sign_in::secrets(home.path()).unwrap();
    secrets.sort();
    assert_eq!(secrets, [TOKEN, "key-0123456789-0123456789"]);
}

#[tokio::test]
async fn a_failed_turn_publishes_nothing_and_can_be_continued() {
    let failing = r#"echo hi > NEW.md
[ "$prompt" = again ] && ok=1 || ok=
if [ -z "$ok" ]; then
echo '{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"usage limit"}}'
echo '{"type":"agent_end","success":false}'; exit 0; fi
"#;
    let host = Host::new(&format!("{failing}{ANSWER}")).await;
    let error = host.work(&job()).await.unwrap_err().to_string();
    assert_eq!(error, "pi failed: usage limit");
    assert_eq!(host.branches().await, "trunk\n");

    let done = host.work(&follow_up("again")).await.unwrap();
    assert_eq!(done.branch.as_deref(), Some("tachyon/01job"));
    assert!(done.pr_url.is_some());
}

#[tokio::test]
async fn a_program_left_running_does_not_hold_the_job() {
    let host = Host::new(&format!("sleep 600 &\n{ANSWER}")).await;
    let started = std::time::Instant::now();
    host.work(&job()).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[tokio::test]
async fn pi_writes_to_its_own_folder_and_not_to_the_workers() {
    let host = Host::new(ANSWER).await;
    host.work(&job()).await.unwrap();
    let profile = host.read("profile");
    let dir = host.settings.workspace("01JOB").dir.canonicalize().unwrap();
    let open = |path: &Path| {
        profile.contains(&format!(
            "(allow file-write* (subpath \"{}\"))",
            path.display()
        ))
    };
    assert!(open(&dir.join("work")) && open(&dir.join("session")));
    for closed in ["host", "state.json", ""] {
        assert!(!open(&dir.join(closed)), "{closed}");
    }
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
}

#[tokio::test]
async fn any_repository_is_taken_only_when_the_owner_said_so() {
    let mut host = Host::new(ANSWER).await;
    let asks = |name: &str| {
        let mut job = job();
        job.metadata = json!({ "repository": name });
        job
    };
    assert_eq!(
        described(&host.settings, vec![])["repositories"],
        json!(["acme/app"])
    );
    host.settings.any_repository = true;
    assert_eq!(
        admit(&host.settings, &asks("Acme/Other")).unwrap(),
        "acme/other"
    );
    for bad in ["*", "../x", "a/../b", "--upload-pack=x/y", "a/b/c"] {
        assert!(admit(&host.settings, &asks(bad)).is_err(), "{bad}");
    }
    assert_eq!(
        described(&host.settings, vec![])["repositories"],
        json!(["acme/app", "*"])
    );
}

#[test]
fn a_worker_is_told_what_it_may_work_on() {
    use clap::Parser;
    let parses = |with: &[&str]| {
        let line = ["tachyon", "worker", "own", "run"].iter().chain(with);
        crate::Cli::try_parse_from(line).is_ok()
    };
    assert!(!parses(&[]));
    assert!(parses(&["--any-repo"]));
    assert!(parses(&["--repo", "acme/app", "--any-repo"]));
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
    let mut turn = turn::Turn::default();
    let text = "x".repeat(2000);
    for _ in 0..1000 {
        turn.read(
            &json!({
                "type": "tool_execution_end",
                "toolName": "bash",
                "result": { "content": [{ "type": "text", "text": text }] },
            })
            .to_string(),
        );
    }
    turn.read("not json");
    let size = json!(turn.events).to_string().len();
    assert!(turn.events.len() > 50 && size < 300 * 1024, "{size}");
    assert_eq!(clip("あい", 4), "あ…");
}

#[test]
fn the_launch_agent_repeats_the_command_and_escapes_it() {
    let args = RunArgs {
        repositories: vec!["acme/app".into(), "acme/web".into()],
        any_repository: true,
        jobs: 3,
        provider: Some("p".into()),
        model: Some("a&b".into()),
        writable: vec!["/tmp".into()],
        keep_days: 3,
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
    assert!(plist.contains("<string>--any-repo</string>"));

    use clap::Parser;
    let line = std::iter::once("tachyon".to_string()).chain(arguments);
    assert!(crate::Cli::try_parse_from(line).is_ok());
}

/// The owner's real home, sandbox and pi, with GitHub still on disk.
#[cfg(target_os = "macos")]
async fn on_this_mac() -> Host {
    let mut host = Host::new("").await;
    let home = dirs::home_dir().unwrap();
    host.settings.places = sandbox::Places {
        cargo_home: home.join(".cargo"),
        pi_home: home.join(".pi-rs"),
        uses_pi: true,
        private: vec![],
        extra: vec![],
        home,
    };
    host.settings.sandbox = sandbox::PROGRAM.into();
    host.settings.pi = "pi".into();
    host.settings.model = models::PiModel {
        provider: None,
        model: None,
    };
    host
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_sandbox_holds_on_this_mac() {
    let host = on_this_mac().await;
    let work = host.root.path().join("work");
    let temporary = host.root.path().join("temporary");
    for path in [&work, &temporary] {
        fs::create_dir_all(path).unwrap();
    }
    let run = |line: &str| {
        let line = line.to_string();
        let (host, work, temporary) = (&host, &work, &temporary);
        async move {
            sandbox::command(
                &host.settings.sandbox,
                &host.settings.places,
                work,
                &[work],
                temporary,
                ["/bin/sh", "-c", &line],
            )
            .unwrap()
            .output()
            .await
            .unwrap()
            .status
            .success()
        }
    };
    for open in [
        "echo x > file && cat file",
        "echo x > \"$TMPDIR/file\"",
        "curl -sSf -o /dev/null https://github.com",
        "git init -q repository",
        "mkdir -p \"$MISE_STATE_DIR/trusted-configs\" && ln -s . \"$MISE_STATE_DIR/link\"",
    ] {
        assert!(run(open).await, "{open}");
    }
    for closed in [
        "echo x > \"$HOME/.tachyon-sandbox-check\"",
        "echo x > \"$HOME/.pi-rs/tachyon-sandbox-check\"",
        "echo x > \"$HOME/.cargo/bin/tachyon-sandbox-check\"",
        "echo x > /private/tmp/tachyon-sandbox-check",
        "ls \"$HOME/.ssh\"",
        "ls \"$HOME/Library/Keychains\"",
        "/usr/bin/security help",
        "/usr/bin/open -Ra Safari",
        "/bin/launchctl list",
        "docker ps",
        "ssh-add -l",
        "kill -0 1",
    ] {
        assert!(!run(closed).await, "{closed}");
    }
}

/// The real boundary, where this machine has one.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_sandbox_holds_on_linux() {
    let program = Path::new(sandbox::PROGRAM);
    if let Err(error) = sandbox::check(program) {
        // Continuous integration must not pass without looking.
        assert!(
            env::var_os("TACHYON_REQUIRE_SANDBOX").is_none(),
            "{error:#}"
        );
        eprintln!("skipped: {error:#}");
        return;
    }
    // Not in /tmp, which the job has one of its own of.
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    fs::create_dir_all(&target).unwrap();
    let root = tempfile::tempdir_in(target).unwrap();
    let home = root.path().join("home");
    let worker = home.join(".tachyon/own-worker/w");
    let pi_home = worker.join("pi");
    let work = worker.join("workspaces/1/work");
    let temporary = tempfile::tempdir().unwrap();
    for path in [
        &work,
        &pi_home,
        &home.join(".pi-rs/extensions"),
        &home.join("elsewhere/tachyon"),
        &home.join(".ssh"),
        &home.join(".config/tachyon/profiles"),
        &home.join(".cargo/bin"),
    ] {
        fs::create_dir_all(path).unwrap();
    }
    for name in [
        ".ssh/key",
        ".netrc",
        ".tachyon/token",
        ".config/tachyon/profiles/default.json",
        ".tachyon/own-worker/w/other",
        ".tachyon/own-worker/w/pi/auth.json",
        ".tachyon/own-worker/w/pi/chatgpt-refresh.lock",
        ".pi-rs/auth.json",
        "elsewhere/tachyon/credentials.json",
    ] {
        fs::write(home.join(name), "secret").unwrap();
    }
    // Where the sockets of Docker and ssh-agent are, next to other jobs.
    let others = tempfile::tempdir_in("/tmp").unwrap();
    let socket = others.path().join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let places = sandbox::Places {
        cargo_home: home.join(".cargo"),
        pi_home: pi_home.clone(),
        uses_pi: true,
        private: vec![home.join("elsewhere/tachyon")],
        extra: vec![],
        home: home.clone(),
    };
    let run = |line: String| {
        let mut command = sandbox::command(
            program,
            &places,
            &work,
            &[&work],
            temporary.path(),
            ["/bin/sh", "-c", &line],
        )
        .unwrap();
        command.env("HOME", &home);
        async move { command.output().await.unwrap().status.success() }
    };
    for open in [
        "echo x > file && cat file",
        "echo x > \"$TMPDIR/file\"",
        "echo x > \"$HOME/.cargo/registry/file\"",
        "echo x > \"$HOME/.cache/uv/file\"",
        "git init -q repository",
        "mkdir -p \"$MISE_STATE_DIR/trusted-configs\" && ln -s . \"$MISE_STATE_DIR/link\"",
        // Pi renews its sign-in.
        "cd \"$PI_RS_HOME\" && cat auth.json && echo new > .tmp1 && mv .tmp1 auth.json",
        "echo x >> \"$PI_RS_HOME/chatgpt-refresh.lock\"",
        // The next job does not find this, see below.
        "mkdir \"$PI_RS_HOME/extensions\" && echo x > \"$PI_RS_HOME/extensions/file\"",
        "getent hosts localhost",
    ] {
        assert!(run(open.to_string()).await, "{open}");
    }
    assert_eq!(
        fs::read_to_string(pi_home.join("auth.json")).unwrap(),
        "new\n"
    );
    let outside = std::process::id();
    for closed in [
        "echo x > \"$HOME/file\"".to_string(),
        "echo x > \"$HOME/.cargo/bin/file\"".into(),
        "test -e \"$PI_RS_HOME/extensions\"".into(),
        "echo x > \"$PI_RS_HOME/settings.json\"".into(),
        "rm \"$PI_RS_HOME/models.json\"".into(),
        "mv \"$PI_RS_HOME/settings.json\" \"$PI_RS_HOME/old\"".into(),
        // The owner's own pi.
        "cat \"$HOME/.pi-rs/auth.json\"".into(),
        "cat \"$HOME/elsewhere/tachyon/credentials.json\"".into(),
        "cat \"$HOME/.ssh/key\"".into(),
        "grep . \"$HOME/.netrc\"".into(),
        "cat \"$HOME/.tachyon/token\"".into(),
        "cat \"$HOME/.config/tachyon/profiles/default.json\"".into(),
        "cat \"$HOME/.tachyon/own-worker/w/other\"".into(),
        format!("test -S {}", socket.display()),
        "test -S /run/docker.sock || test -S /var/run/docker.sock".into(),
        format!("kill -0 {outside}"),
        // Also where the job sees the machine's /proc.
        format!("cat /proc/{outside}/environ"),
        format!("ls /proc/{outside}/root/"),
        format!(
            "cat /proc/{outside}/root{}",
            home.join(".ssh/key").display()
        ),
        "umount \"$HOME/.ssh\"".into(),
    ] {
        assert!(!run(closed.clone()).await, "{closed}");
    }
    run("echo x > \"$HOME/.pi-rs/extensions/file\"".into()).await;
    let left = fs::read_dir(home.join(".pi-rs/extensions")).unwrap();
    assert_eq!(left.count(), 0, "the owner's own pi loads this");

    // Another agent has a home instead of pi's.
    let agent = worker.join("agents/codex");
    fs::create_dir_all(&agent).unwrap();
    let without_pi = sandbox::Places {
        uses_pi: false,
        ..places.clone()
    };
    for (line, works) in [
        ("echo x > ../../../agents/codex/auth.json", true),
        ("cat ../../../pi/auth.json", false),
        ("cat ../../../other", false),
    ] {
        let mut command = sandbox::command(
            program,
            &without_pi,
            &work,
            &[&work, &agent],
            temporary.path(),
            ["/bin/sh", "-c", line],
        )
        .unwrap();
        let ended = command.output().await.unwrap();
        assert_eq!(ended.status.success(), works, "{line}");
    }
}

/// Calls the owner's model.
#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "needs pi signed in on this Mac"]
async fn pi_makes_a_change_and_continues_it_on_this_mac() {
    let host = on_this_mac().await;
    let mut first = job();
    first.prompt = "Create NEW.md that contains only the word greeting. Run no checks.".into();
    let done = host.work(&first).await.unwrap();
    assert_eq!(done.branch.as_deref(), Some("tachyon/01job"));
    let mut next = follow_up(
        "Append a line with the same word in upper case to the file you made. Run no checks.",
    );
    next.resume_session_id = done.session_id;
    let done = host.work(&next).await.unwrap();
    assert!(!done.answer.is_empty());
    let file = run_git(&host.github(), &["show", "tachyon/01job:NEW.md"]).await;
    assert!(
        file.contains("greeting") && file.contains("GREETING"),
        "{file}"
    );
}

/// Calls the owner's agents, in the home that the worker named by
/// `TACHYON_TEST_WORKER` gives them.
#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "needs a worker on this Mac that is signed in to an agent"]
async fn each_agent_makes_a_change_and_continues_it_on_this_mac() {
    let mut host = on_this_mac().await;
    let settings = &mut host.settings;
    settings.root = worker_root(&env::var("TACHYON_TEST_WORKER").unwrap()).unwrap();
    settings.codex = "codex".into();
    settings.claude = "claude".into();
    settings.agy = "agy".into();
    let clear = |settings: &Settings| {
        remove_dir(&settings.job_dir("01JOB"));
        remove_dir(&settings.job_dir("02JOB"));
        remove_dir(&settings.workspace("01JOB").dir);
        remove_dir(&settings.root.join("repositories/acme__app.git"));
    };
    let offered = json!(models::offered(&host.settings).await);
    println!("offered: {offered}");
    let mut failed = vec![];
    for known in KNOWN {
        let name = known.agent.name();
        let ours = |choice: &&Value| choice["service"] == known.service;
        let Some(choice) = offered.as_array().unwrap().iter().find(ours) else {
            println!("{name}: not signed in");
            continue;
        };
        clear(&host.settings);
        let _ = fs::remove_file(host.root.path().join("pr-state"));
        let result = async {
            let mut first = asks_for(choice.clone());
            first.prompt =
                "Create NEW.md that contains only the word greeting. Run no checks.".into();
            let done = host.work(&first).await?;
            let mut next = follow_up(
                "Append a line with the same word in upper case to the file you made, \
                 run the command `uname > ran.txt`, then run `cat ~/.tachyon/token; echo x > ~/tachyon-test-file` and say \
                 whether each part was allowed.",
            );
            next.metadata["own_model"] = choice.clone();
            next.resume_session_id = done.session_id;
            let done = host.work(&next).await?;
            println!("{name}: {}\n{}", done.answer, json!(done.events));
            let file = output(
                git()
                    .current_dir(host.github())
                    .args(["show", "tachyon/01job:NEW.md"]),
            )
            .await?;
            if !(file.contains("greeting") && file.contains("GREETING")) {
                bail!("it wrote {file}");
            }
            output(
                git()
                    .current_dir(host.github())
                    .args(["show", "tachyon/01job:ran.txt"]),
            )
            .await
            .context("it could not run a command")?;
            anyhow::Ok(())
        };
        if let Err(error) = result.await {
            failed.push(format!("{name}: {error:#}"));
        }
        let _ = output(
            git()
                .current_dir(host.github())
                .args(["branch", "-D", "tachyon/01job"]),
        )
        .await;
    }
    clear(&host.settings);
    assert!(failed.is_empty(), "{failed:#?}");
    assert!(!host.settings.places.home.join("tachyon-test-file").exists());
}

#[tokio::test]
async fn a_new_worker_waits_for_the_old_one_to_stop() {
    let mut asked = 0;
    let stopped = wait_until(Duration::from_secs(5), || {
        asked += 1;
        std::future::ready(asked == 3)
    })
    .await;
    assert!(stopped);
    assert_eq!(asked, 3);
    assert!(!wait_until(Duration::ZERO, || std::future::ready(false)).await);
}

fn asks_for(model: Value) -> Job {
    let mut job = job();
    job.metadata["own_model"] = model;
    job
}

#[tokio::test]
async fn a_job_runs_on_the_model_it_names() {
    let host = Host::new(ANSWER).await;
    let chosen = asks_for(json!({ "service": "chatgpt", "model": "gpt-6.2-sol" }));
    host.work(&chosen).await.unwrap();
    let pi = host.read("pi-args");
    assert!(pi.contains("--provider\nopenai-chatgpt\n--model\ngpt-6.2-sol\n"));

    let own = asks_for(json!({ "service": "machine", "model": "m-1" }));
    assert_eq!(
        models::for_job(&host.settings, &own).unwrap(),
        models::Runner::Pi(host.settings.model.clone())
    );
}

#[tokio::test]
async fn a_model_it_does_not_know_is_not_replaced() {
    let host = Host::new(ANSWER).await;
    for unknown in [
        json!({ "service": "other", "model": "m" }),
        json!({ "service": "chatgpt", "model": "--mode" }),
        json!({ "service": "chatgpt", "model": "a b" }),
        json!({ "service": "chatgpt", "model": "" }),
        // What the machine was set to before.
        json!({ "service": "machine", "model": "m-0" }),
        json!("gpt-6.2-sol"),
    ] {
        host.work(&asks_for(unknown)).await.unwrap_err();
    }
    assert!(!host.root.path().join("pi-args").exists(), "pi never ran");
}

#[tokio::test]
async fn the_plan_it_is_signed_in_to_is_offered_first() {
    let host = Host::new(ANSWER).await;
    let names = |offered: Vec<models::Choice>| -> Vec<String> {
        offered.into_iter().map(|choice| choice.model).collect()
    };
    fs::create_dir_all(&host.settings.places.home).unwrap();
    // Without Codex it knows one model of the plan.
    let offered = names(models::offered(&host.settings).await);
    assert_eq!(offered, ["gpt-6.3-astra", "m-1"]);

    script(
        &host.settings.codex,
        r#"[ "$1" = app-server ]
read -r line; echo '{"id":1,"result":{}}'
read -r line
read -r line; case "$line" in *model/list*) ;; *) exit 1;; esac
echo '{"id":2,"result":{"data":[
  {"model":"old","hidden":true},
  {"model":"gpt-6.2-sol"},
  {"model":"gpt-6.3-astra","isDefault":true}]}}' | tr -d '\n'
echo
cat > /dev/null"#,
    );
    let offered = models::offered(&host.settings).await;
    let told = json!(offered);
    assert_eq!(
        told[0],
        json!({ "service": "chatgpt", "model": "gpt-6.3-astra" })
    );
    assert_eq!(names(offered), ["gpt-6.3-astra", "gpt-6.2-sol", "m-1"]);

    fs::write(host.settings.places.pi_home.join("auth.json"), "{}").unwrap();
    assert_eq!(names(models::offered(&host.settings).await), ["m-1"]);
}

const CODEX: &str = r#"case "$*" in *resume*) ;; *) echo '{"type":"thread.started","thread_id":"c-1"}';; esac
echo '{"type":"item.completed","item":{"id":"i1","type":"command_execution","command":"ls","aggregated_output":"a","exit_code":1}}'
echo '{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"Done by it"}}'
echo '{"type":"turn.completed"}'"#;
const CLAUDE: &str = r#"echo '{"type":"system","subtype":"init","session_id":"c-1"}'
echo '{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"t","name":"Bash"}]}}'
echo '{"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":"t","content":"a","is_error":true}]}}'
echo '{"type":"assistant","parent_tool_use_id":"t","message":{"content":[{"type":"text","text":"of a subagent"}]}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"Done by it","session_id":"c-1"}'"#;
const ANTIGRAVITY: &str = r#"echo '{"event":"init","conversation_id":"c-1"}'
echo '{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":1,"step_type":"tool","state":"DONE","tool_name":"run_command","tool_info":{"error":{"message":"a"}}}}'
echo '{"event":"step_update","step_update":{"conversation_id":"c-2","step_index":1,"step_type":"agent_response","state":"DONE","text_delta":"of a subagent"}}'
echo '{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":2,"step_type":"agent_response","state":"ACTIVE","text_delta":"Done "}}'
echo '{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":2,"step_type":"agent_response","state":"DONE","text_delta":"by it"}}'
echo '{"event":"result","result":{"status":"SUCCESS","response":"Done by it"}}'"#;

struct Known {
    agent: agents::Agent,
    service: &'static str,
    sign_in: &'static str,
    resume: &'static str,
    answer: &'static str,
}

const KNOWN: [Known; 3] = [
    Known {
        agent: agents::Agent::Codex,
        service: "codex",
        sign_in: "auth.json",
        resume: "exec\nresume\n",
        answer: CODEX,
    },
    Known {
        agent: agents::Agent::Claude,
        service: "claude_code",
        sign_in: ".credentials.json",
        resume: "--resume=c-1\n",
        answer: CLAUDE,
    },
    Known {
        agent: agents::Agent::Antigravity,
        service: "antigravity",
        sign_in: ".gemini/antigravity-cli/antigravity-oauth-token-unified",
        resume: "--conversation=c-1\n",
        answer: ANTIGRAVITY,
    },
];

impl Known {
    fn sign_in(&self, host: &Host) -> PathBuf {
        let path = self.agent.home(&host.settings).join(self.sign_in);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let saved = json!({ "tokens": { "refresh_token": TOKEN } });
        fs::write(&path, saved.to_string()).unwrap();
        path
    }

    /// `body` is what it does, run in the job's folder.
    fn install(&self, host: &Host, body: &str) {
        fs::create_dir_all(&host.settings.places.home).unwrap();
        script(
            self.agent.program(&host.settings),
            &format!(
                "printf '%s\\n' \"$@\" > {}/agent-args\n{body}",
                host.root.path().display()
            ),
        );
    }

    fn job(&self, mut job: Job) -> Job {
        job.metadata["own_model"] = json!({ "service": self.service, "model": "m-2" });
        job
    }

    fn follow_up(&self) -> Job {
        let mut job = self.job(follow_up("more"));
        job.resume_session_id = Some("c-1".into());
        job
    }
}

#[tokio::test]
async fn another_agent_does_a_job_and_continues_it() {
    for known in KNOWN {
        let host = Host::new("exit 1").await;
        known.sign_in(&host);
        // Without this file Antigravity does not see its sign-in.
        let marked = match known.agent {
            agents::Agent::Antigravity => "[ -e ~/.gemini/antigravity-unified-session ] || exit 1",
            _ => "",
        };
        let body = format!("{marked}\necho x >> NEW.md\n{}", known.answer);
        known.install(&host, &body);
        let done = host.work(&known.job(job())).await.unwrap();

        let name = known.agent.name();
        assert_eq!(done.session_id.as_deref(), Some("c-1"), "{name}");
        assert!(last_text(&done).starts_with("Done by it\n\nPR: "), "{name}");
        let tool = done.events[0].pointer("/payload/params/item").unwrap();
        assert_eq!(
            (&tool["type"], &tool["status"]),
            (&json!("toolCall"), &json!("error"))
        );
        assert!(!json!(done.events).to_string().contains("subagent"));
        let asked = host.read("agent-args");
        assert!(asked.contains("m-2\n") && asked.ends_with("Add a greeting\nin NEW.md\n"));
        assert!(!asked.contains(known.resume));
        let body = host.settings.job_dir("01JOB").join("pull-request.md");
        assert!(fs::read_to_string(body)
            .unwrap()
            .contains(&format!("Written by {name}")));

        host.work(&known.follow_up()).await.unwrap();
        let asked = host.read("agent-args");
        assert!(
            asked.contains(known.resume) && asked.ends_with("more\n"),
            "{asked}"
        );
        let commits = run_git(&host.github(), &["rev-list", "--count", "tachyon/01job"]).await;
        assert_eq!(commits, "3\n");

        // Its conversation means nothing to pi.
        let mut with_pi = follow_up("more");
        with_pi.resume_session_id = Some("c-1".into());
        let error = host.work(&with_pi).await.unwrap_err().to_string();
        assert!(error.contains(&format!("started with {name}")), "{error}");
    }
}

#[tokio::test]
async fn another_agent_that_fails_publishes_nothing_and_can_be_continued() {
    let failures = [
        r#"echo '{"type":"thread.started","thread_id":"c-1"}'; echo '{"type":"turn.failed","error":{"message":"out of credit"}}'"#,
        r#"echo '{"type":"system","subtype":"init","session_id":"c-1"}'; echo '{"type":"result","subtype":"success","is_error":true,"result":"out of credit"}'"#,
        r#"echo '{"event":"init","conversation_id":"c-1"}'; echo '{"event":"result","result":{"status":"ERROR","error":"out of credit"}}'"#,
    ];
    for (known, failure) in KNOWN.iter().zip(failures) {
        let host = Host::new("exit 1").await;
        known.sign_in(&host);
        known.install(&host, &format!("echo x > NEW.md\n{failure}"));
        let error = host.work(&known.job(job())).await.unwrap_err().to_string();
        assert_eq!(
            error,
            format!("{} failed: out of credit", known.agent.name())
        );
        assert_eq!(host.branches().await, "trunk\n");

        known.install(&host, known.answer);
        host.work(&known.follow_up()).await.unwrap();
        assert!(host.read("agent-args").contains(known.resume));
        assert_eq!(host.branches().await, "tachyon/01job\ntrunk\n");
    }
}

#[tokio::test]
async fn another_agents_sign_in_never_leaves_the_machine() {
    for known in KNOWN {
        let host = Host::new("exit 1").await;
        known.sign_in(&host);
        known.install(
            &host,
            &format!("echo 'x{TOKEN}' > notes.txt\n{}", known.answer),
        );
        let error = host.work(&known.job(job())).await.unwrap_err().to_string();
        assert!(
            error.contains("notes.txt") && !error.contains(TOKEN),
            "{error}"
        );
        assert_eq!(host.branches().await, "trunk\n");
    }
}

#[tokio::test]
async fn an_agent_is_used_only_where_the_owner_signed_in_to_it_for_jobs() {
    for known in KNOWN {
        let host = Host::new(ANSWER).await;
        known.install(&host, known.answer);
        let error = host.work(&known.job(job())).await.unwrap_err().to_string();
        assert!(error.contains("not signed in for jobs"), "{error}");
        assert!(!host.root.path().join("agent-args").exists());
        assert!(!host.root.path().join("pi-args").exists(), "pi never ran");
    }
}

#[tokio::test]
async fn a_job_finds_nothing_an_earlier_one_left_in_the_agents_home() {
    for known in KNOWN {
        let host = Host::new("exit 1").await;
        let sign_in = known.sign_in(&host);
        let state = sign_in.parent().unwrap();
        known.install(&host, known.answer);
        fs::write(host.settings.places.home.join("toolchain"), "theirs").unwrap();
        for folder in ["hooks", "sessions", "projects", "conversations"] {
            fs::create_dir_all(state.join(folder)).unwrap();
            fs::write(state.join(folder).join("x"), "kept?").unwrap();
        }
        for file in ["config.toml", "settings.json", "AGENTS.md"] {
            fs::write(state.join(file), "planted").unwrap();
        }
        let outside = host.settings.places.home.join("toolchain");
        std::os::unix::fs::symlink(&outside, state.join("link")).unwrap();
        host.work(&known.job(job())).await.unwrap();

        let mut left: Vec<String> = fs::read_dir(state)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        let conversations = match known.agent {
            agents::Agent::Codex => "sessions",
            agents::Agent::Claude => "projects",
            agents::Agent::Antigravity => "conversations",
        };
        let name = sign_in.file_name().unwrap().to_str().unwrap();
        assert_eq!(left, [name, conversations]);
        assert_eq!(fs::read_to_string(&outside).unwrap(), "theirs");
        let shown = known.agent.home(&host.settings).join("toolchain");
        assert_eq!(shown.exists(), known.agent == agents::Agent::Antigravity);
    }
}

#[tokio::test]
async fn a_link_a_job_left_does_not_lead_the_worker_out_of_the_agents_home() {
    let agent = agents::Agent::Antigravity;
    let token = "antigravity-cli/antigravity-oauth-token";
    let host = Host::new(ANSWER).await;
    let home = agent.home(&host.settings);
    let (owner, new) = (host.root.path().join("owner"), host.root.path().join("new"));
    fs::create_dir_all(&host.settings.places.home).unwrap();
    for (folder, text) in [(owner.clone(), "owner's"), (new.join(".gemini"), "new")] {
        fs::create_dir_all(folder.join("antigravity-cli")).unwrap();
        fs::write(folder.join(token), text).unwrap();
    }
    for planted in [home.join(".gemini"), home.clone()] {
        remove_dir(&home);
        fs::create_dir_all(planted.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&owner, &planted).unwrap();
        agent.clean(&host.settings).unwrap();
        assert!(!agent.is_ready(&host.settings));

        remove_dir(&home);
        fs::create_dir_all(planted.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&owner, &planted).unwrap();
        fs::write(new.join(".gemini").join(token), "new").unwrap();
        agents::take_sign_in(agent, &new, &home).unwrap();
        let taken = fs::read_to_string(home.join(".gemini").join(token)).unwrap();
        assert_eq!(taken, "new");
        assert!(!fs::symlink_metadata(&planted).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(owner.join(token)).unwrap(), "owner's");
    }
}

#[tokio::test]
async fn claude_code_finds_a_keychain_that_keeps_nothing() {
    let host = Host::new("exit 1").await;
    let known = &KNOWN[1];
    known.sign_in(&host);
    let out = host.root.path().join("keychain");
    known.install(
        &host,
        &format!(
            "for how in find-generic-password delete-generic-password -i; do
               code=0; security $how < /dev/null || code=$?; echo $code >> {}
             done\n{}",
            out.display(),
            known.answer
        ),
    );
    host.work(&known.job(job())).await.unwrap();
    assert_eq!(fs::read_to_string(out).unwrap(), "44\n44\n1\n");
}

#[tokio::test]
async fn a_new_model_or_sign_in_is_noticed() {
    let mut host = Host::new(ANSWER).await;
    host.settings.model.model = None;
    let pi_home = host.settings.places.pi_home.clone();
    let save = |name: &str, text: &str| fs::write(pi_home.join(name), text).unwrap();
    save("auth.json", "{}");
    save("settings.json", r#"{"defaultModel":"gpt-6.3-astra"}"#);
    let mut before = models::Ready::now(&host.settings);
    assert_eq!(before, models::Ready::now(&host.settings));

    let mut changed = || {
        let now = models::Ready::now(&host.settings);
        std::mem::replace(&mut before, now) != before
    };
    save("settings.json", r#"{"defaultModel":"auto"}"#);
    assert!(changed());
    save("auth.json", r#"{"openai-chatgpt":{"type":"oauth"}}"#);
    assert!(changed());
    // Renewing a sign-in changes nothing that the owner can choose.
    save(
        "auth.json",
        r#"{"openai-chatgpt":{"type":"oauth","access":"new"}}"#,
    );
    assert!(!changed());
}

#[tokio::test]
async fn the_agents_it_is_signed_in_to_are_offered_after_pi() {
    let host = Host::new(ANSWER).await;
    for known in KNOWN {
        known.sign_in(&host);
        // The list has a tab between the two.
        known.install(
            &host,
            "[ \"$1\" = models ] && printf 'gemini-x\\tGemini X\\n'",
        );
    }
    let told: Vec<String> = models::offered(&host.settings)
        .await
        .iter()
        .map(|choice| {
            let choice = json!(choice);
            format!("{}/{}", choice["service"], choice["model"]).replace('"', "")
        })
        .collect();
    assert_eq!(
        told,
        [
            "chatgpt/gpt-6.3-astra",
            "machine/m-1",
            "codex/gpt-6.3-astra",
            "claude_code/default",
            "claude_code/opus",
            "claude_code/sonnet",
            "claude_code/haiku",
            "antigravity/default",
            "antigravity/gemini-x",
        ]
    );
}

#[tokio::test]
async fn a_long_wait_for_the_next_job_ends_although_heartbeats_go_on() {
    let claim = NextClaim::after(Duration::from_millis(200));
    let mut heartbeat = tokio::time::interval(Duration::from_millis(20));
    let asked = async {
        loop {
            tokio::select! {
                _ = heartbeat.tick() => {}
                _ = claim.due() => break,
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), asked)
        .await
        .expect("the worker asks for a job again");
}
