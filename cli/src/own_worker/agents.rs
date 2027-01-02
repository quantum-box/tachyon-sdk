//! Coding agents besides pi: the owner's Codex, Claude Code and Antigravity.
//!
//! The worker runs the unmodified command line tools in the same sandbox as
//! pi. Each has a home of the worker's own there, apart from the one the
//! owner uses, and the owner signs in to it once (`own sign-in`). So a job
//! cannot reach the sign-in, the settings or the conversations of the agent
//! outside the sandbox, and two programs never renew one sign-in. The tool
//! signs in by itself: the worker reads the sign-in only to keep it out of
//! what it publishes.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, clap::ValueEnum)]
pub(super) enum Agent {
    Codex,
    #[value(alias = "claude-code")]
    Claude,
    #[value(alias = "agy")]
    Antigravity,
}

/// Variables that would choose another account, home or payment.
const FOREIGN: &[&str] = &[
    "ANTHROPIC_",
    "ANTIGRAVITY_",
    "CLAUDE",
    "CODEX_",
    "GEMINI_",
    "GOOGLE_",
    "OPENAI_",
];

/// Leaves the model to the agent.
const DEFAULT: &str = "default";
/// Claude Code's own names, which stay when a version is replaced.
const CLAUDE_MODELS: &[&str] = &[DEFAULT, "opus", "sonnet", "haiku"];

/// These need someone who answers, or publish something by themselves.
const CLAUDE_CLOSED_TOOLS: &str = "AskUserQuestion,EnterPlanMode,ExitPlanMode,Artifact";

impl Agent {
    pub(super) const ALL: [Self; 3] = [Self::Codex, Self::Claude, Self::Antigravity];

    /// What the owner knows it as.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Antigravity => "Antigravity",
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
        }
    }

    pub(super) fn program(self, settings: &Settings) -> &Path {
        match self {
            Self::Codex => &settings.codex,
            Self::Claude => &settings.claude,
            Self::Antigravity => &settings.agy,
        }
    }

    pub(super) fn home(self, settings: &Settings) -> PathBuf {
        settings.root.join("agents").join(self.word())
    }

    /// Where it keeps its state below [`Self::home`].
    fn state(self, home: &Path) -> PathBuf {
        match self {
            Self::Codex | Self::Claude => home.into(),
            Self::Antigravity => home.join(".gemini").join("antigravity-cli"),
        }
    }

    fn is_sign_in(self, name: &std::ffi::OsStr) -> bool {
        match self {
            Self::Codex => name == "auth.json",
            Self::Claude => name == ".credentials.json",
            // The rest of the name depends on the version and the account.
            Self::Antigravity => name
                .to_string_lossy()
                .starts_with("antigravity-oauth-token"),
        }
    }

    /// The files of its sign-in that are at `home`.
    fn sign_in_files(self, home: &Path) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(self.state(home)) else {
            return vec![];
        };
        entries
            .flatten()
            .filter(|entry| self.is_sign_in(&entry.file_name()) && entry.path().is_file())
            .map(|entry| entry.path())
            .collect()
    }

    /// Its conversations: folders of files that go when they are old.
    fn conversations(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &["sessions"],
            Self::Claude => &["projects"],
            Self::Antigravity => &["conversations", "brain"],
        }
    }

    fn is_signed_in(self, home: &Path) -> bool {
        !self.sign_in_files(home).is_empty()
    }

    pub(super) fn is_ready(self, settings: &Settings) -> bool {
        self.is_signed_in(&self.home(settings)) && subscriptions::installed(self.program(settings))
    }

    /// Its own home, and nothing that would have it act as someone else.
    /// `temporary` stays while it runs.
    pub(super) fn prepare(
        self,
        home: &Path,
        temporary: &Path,
        command: &mut Command,
    ) -> Result<()> {
        for (key, _) in env::vars_os() {
            let key = key.to_string_lossy();
            if FOREIGN.iter().any(|prefix| key.starts_with(prefix)) {
                command.env_remove(&*key);
            }
        }
        match self {
            Self::Codex => command.env("CODEX_HOME", home),
            Self::Claude => command
                .env("CLAUDE_CONFIG_DIR", home)
                // The owner's connections to other services.
                .env("ENABLE_CLAUDEAI_MCP_SERVERS", "false")
                .env("CLAUDE_CODE_DISABLE_ARTIFACT", "1")
                .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
                // The turn ends with the process, and they with it.
                .env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1")
                .env("DISABLE_AUTOUPDATER", "1")
                // It makes a folder for its commands in /tmp itself otherwise.
                .env("CLAUDE_CODE_TMPDIR", temporary),
            // It knows no other way to be given one. See `link_home`.
            Self::Antigravity => command.env("HOME", home),
        };
        match self {
            Self::Codex => {}
            Self::Claude => {
                command.env("PATH", without_keychain_tool(temporary)?);
            }
            Self::Antigravity => mark_sign_in(&self.sign_in_files(home), home)?,
        }
        Ok(())
    }

    /// The agent in the sandbox, with its home as its folder. A job may have
    /// left settings there, so it never runs outside.
    pub(super) fn command(
        self,
        settings: &Settings,
        temporary: &Path,
        arguments: &[&str],
    ) -> Result<Command> {
        let home = self.home(settings);
        let places = sandbox::Places {
            uses_pi: false,
            ..settings.places.clone()
        };
        let mut command = sandbox::command(
            &settings.sandbox,
            &places,
            &home,
            &[&home],
            temporary,
            std::iter::once(self.program(settings).as_os_str())
                .chain(arguments.iter().map(std::ffi::OsStr::new)),
        )?;
        self.prepare(&home, temporary, &mut command)?;
        Ok(command)
    }

    /// One turn. The sandbox around it is the boundary, so the agent's own,
    /// which cannot start inside another, is off. Neither the repository nor
    /// an earlier job can add settings, hooks or MCP servers.
    pub(super) fn arguments(
        self,
        model: &str,
        resumed: Option<&str>,
        instructions: &str,
        prompt: &str,
    ) -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        let mut add = |more: &[&str]| all.extend(more.iter().map(|one| one.to_string()));
        match self {
            Self::Codex => {
                add(&["exec"]);
                if resumed.is_some() {
                    add(&["resume"]);
                }
                add(&[
                    "--json",
                    "--dangerously-bypass-approvals-and-sandbox",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--skip-git-repo-check",
                    "--disable",
                    "apps",
                    "--disable",
                    "plugins",
                    "--disable",
                    "hooks",
                    "--config",
                    CODEX_FILE_SIGN_IN,
                    "--config",
                    // A JSON string is a TOML string too.
                    &format!("developer_instructions={}", json!(instructions)),
                    "--model",
                    model,
                ]);
            }
            Self::Claude => {
                add(&[
                    "--print",
                    "--verbose",
                    "--output-format=stream-json",
                    "--permission-mode=bypassPermissions",
                    "--setting-sources=",
                    "--strict-mcp-config",
                    &format!("--disallowedTools={CLAUDE_CLOSED_TOOLS}"),
                    // Without the repository's settings its guide for agents
                    // is not loaded either.
                    &format!(
                        "--append-system-prompt={instructions} Before you start, read \
                         AGENTS.md and CLAUDE.md at the root of the repository, where \
                         they exist, and follow them."
                    ),
                ]);
                if model != DEFAULT {
                    add(&[&format!("--model={model}")]);
                }
                if let Some(id) = resumed {
                    add(&[&format!("--resume={id}")]);
                }
            }
            Self::Antigravity => {
                add(&[
                    // A shared server would work outside the sandbox.
                    "--no-server",
                    "--output-format=stream-json",
                    "--dangerously-skip-permissions",
                    "--disable-slash-commands",
                ]);
                if model != DEFAULT {
                    add(&[&format!("--model={model}")]);
                }
                if let Some(id) = resumed {
                    add(&[&format!("--conversation={id}")]);
                }
                // It takes no instructions apart from the request.
                add(&[&format!("--print={instructions}\n\nThe request:\n{prompt}")]);
                return all;
            }
        }
        // After `--` a prompt that starts with `-` is not an option.
        add(&["--"]);
        if let (Self::Codex, Some(id)) = (self, resumed) {
            add(&[id]);
        }
        add(&[prompt]);
        all
    }

    /// The models to offer, the one to use by default first.
    pub(super) async fn models(self, settings: &Settings) -> Vec<String> {
        match self {
            Self::Codex => models::listed_by_codex(settings, true).await,
            Self::Claude => CLAUDE_MODELS.iter().map(|name| name.to_string()).collect(),
            Self::Antigravity => {
                let list = async {
                    let temporary = temporary_folder()?;
                    output(&mut self.command(settings, temporary.path(), &["models"])?).await
                };
                let listed = tokio::time::timeout(models::TIMEOUT, list).await;
                // The model it is set to itself works without the list.
                let listed = listed.ok().and_then(Result::ok).unwrap_or_default();
                let names = listed
                    .lines()
                    .filter_map(|line| line.split_whitespace().next())
                    .filter(|name| models::is_model_name(name))
                    .map(str::to_string);
                std::iter::once(DEFAULT.to_string())
                    .chain(names)
                    .take(models::MAX_OFFERED)
                    .collect()
            }
        }
    }

    /// The tokens it signs in with.
    pub(super) fn secrets(self, settings: &Settings) -> Result<Vec<String>> {
        let mut secrets = Vec::new();
        for path in self.sign_in_files(&self.home(settings)) {
            secrets.extend(
                sign_in::tokens(&path)
                    .with_context(|| format!("failed to read the sign-in of {}", self.name()))?,
            );
        }
        Ok(secrets)
    }

    /// Leaves only the sign-in and recent conversations in its home, so that
    /// a job finds nothing another one left for it. Not while one runs.
    pub(super) fn clean(self, settings: &Settings) -> Result<()> {
        let home = self.home(settings);
        let state = self.state(&home);
        make_state(&state, &home)?;
        let mut folder = state.as_path();
        clear(folder, |entry, is_dir| {
            let name = entry.file_name();
            let is_file = entry.file_type()?.is_file();
            let named = |names: &[&str]| names.iter().any(|known| name == *known);
            if is_dir && named(self.conversations()) {
                forget_old_files(&entry.path(), settings.keep)?;
                return Ok(true);
            }
            // Claude Code notes there whose account it is.
            if is_file && self == Self::Claude && name == ".claude.json" {
                keep_account(&entry.path())?;
                return Ok(true);
            }
            Ok(is_file && self.is_sign_in(&name))
        })?;
        while folder != home {
            let kept = folder.file_name().expect("it is below the home");
            folder = folder.parent().expect("it is below the home");
            clear(folder, |entry, _| Ok(entry.file_name() == kept))?;
        }
        if self == Self::Antigravity {
            link_home(&settings.places.home, &home)?;
        }
        Ok(())
    }
}

/// Makes the folders from an agent's home to its state. A job may have put a
/// link in the place of one, which would lead the worker elsewhere, so the
/// outer ones are looked at first and no link is followed.
fn make_state(state: &Path, home: &Path) -> Result<()> {
    let mut folders: Vec<&Path> = state
        .ancestors()
        .take_while(|path| path.starts_with(home))
        .collect();
    folders.reverse();
    for folder in folders {
        if fs::symlink_metadata(folder).is_ok_and(|found| !found.is_dir()) {
            fs::remove_file(folder)?;
        }
        fs::create_dir_all(folder)?;
    }
    Ok(())
}

/// Removes what `keep` does not want to stay. A link is removed, not what it
/// points to, and counts as no folder.
fn clear(dir: &Path, keep: impl Fn(&fs::DirEntry, bool) -> Result<bool>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let is_dir = entry.file_type()?.is_dir();
        if keep(&entry, is_dir)? {
            continue;
        }
        if is_dir {
            fs::remove_dir_all(entry.path())
        } else {
            fs::remove_file(entry.path())
        }
        .with_context(|| format!("failed to remove {}", entry.path().display()))?;
    }
    Ok(())
}

/// Shows an agent that is given another `HOME` the owner's toolchain and
/// caches in it. The sandbox looks at the place behind each link, so this
/// opens nothing.
fn link_home(owner: &Path, home: &Path) -> Result<()> {
    for entry in fs::read_dir(owner)? {
        let name = entry?.file_name();
        if name == ".gemini" {
            continue;
        }
        std::os::unix::fs::symlink(owner.join(&name), home.join(&name))
            .with_context(|| format!("failed to link {}", name.to_string_lossy()))?;
    }
    Ok(())
}

/// Antigravity looks for a sign-in of the newer kind only where this empty
/// file says that there is one.
fn mark_sign_in(files: &[PathBuf], home: &Path) -> Result<()> {
    let newer = |path: &PathBuf| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        name.starts_with("antigravity-oauth-token-unified")
    };
    let folder = home.join(".gemini");
    // No link that a job may have put there is followed.
    if !files.iter().any(newer) || !fs::symlink_metadata(&folder)?.is_dir() {
        return Ok(());
    }
    match fs::File::create_new(folder.join("antigravity-unified-session")) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error.into()),
        _ => Ok(()),
    }
}

const CODEX_FILE_SIGN_IN: &str = "cli_auth_credentials_store=\"file\"";

/// Drops all of Claude Code's state but the account it is signed in to.
fn keep_account(path: &Path) -> Result<()> {
    let state: Value = fs::read(path)
        .ok()
        .and_then(|state| serde_json::from_slice(&state).ok())
        .unwrap_or_default();
    let mut kept = json!({});
    for name in ["oauthAccount", "userID", "hasCompletedOnboarding"] {
        if let Some(value) = state.get(name) {
            kept[name] = value.clone();
        }
    }
    // Not written through a link that a job may have put there.
    fs::remove_file(path)?;
    fs::write(path, kept.to_string())?;
    Ok(())
}

fn forget_old_files(dir: &Path, keep: Duration) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            forget_old_files(&entry.path(), keep)?;
            // Fails while something is left in it.
            let _ = fs::remove_dir(entry.path());
        } else if entry
            .metadata()?
            .modified()
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > keep))
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

#[derive(Args)]
pub(super) struct SignInArgs {
    /// The agent to sign in to.
    agent: Agent,

    /// Worker ID when it is not the default of this machine.
    #[arg(long)]
    worker_id: Option<String>,
}

/// Has the agent itself sign in, into the worker's home of it. A running
/// worker notices.
pub(super) async fn sign_in(args: &SignInArgs) -> Result<()> {
    let agent = args.agent;
    let root = worker_root(&own_worker_id(args.worker_id.as_deref()))?;
    // In an empty home: a job may have left settings in the one it uses.
    let home = root
        .join("agents")
        .join(format!("{}-sign-in", agent.word()));
    if home.exists() {
        remove_dir(&home);
    }
    fs::create_dir_all(&home)?;
    let result = sign_in_at(agent, &home).await;
    if result.is_ok() {
        take_sign_in(agent, &home, &root.join("agents").join(agent.word()))?;
    }
    remove_dir(&home);
    result?;
    println!(
        "Jobs can use {} now. Your worker offers it within a minute.",
        agent.name()
    );
    Ok(())
}

async fn sign_in_at(agent: Agent, home: &Path) -> Result<()> {
    fs::set_permissions(home, private_folder())?;
    let (program, arguments): (&str, &[&str]) = match agent {
        Agent::Codex => ("codex", &["login", "--config", CODEX_FILE_SIGN_IN]),
        Agent::Claude => ("claude", &["auth", "login", "--claudeai"]),
        Agent::Antigravity => ("agy", &["login"]),
    };
    if !subscriptions::installed(Path::new(program)) {
        bail!("{program} is not installed; it must be on PATH");
    }
    let mut command = if cfg!(target_os = "macos") {
        // Jobs cannot read the keychain. An agent that cannot either keeps
        // its sign-in in its home.
        let mut command = Command::new(sandbox::PROGRAM);
        command.arg("-p").arg(sandbox::without_keychain()?);
        command.arg(program);
        command
    } else {
        Command::new(program)
    };
    let temporary = temporary_folder()?;
    agent.prepare(home, temporary.path(), &mut command)?;
    let status = command
        .args(arguments)
        .current_dir(home)
        .status()
        .await
        .with_context(|| format!("failed to start {}", agent.name()))?;
    if !status.success() {
        bail!("{} did not sign in", agent.name());
    }
    if !agent.is_signed_in(home) {
        let names: Vec<String> = fs::read_dir(agent.state(home))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        bail!(
            "{} signed in, but kept it where jobs cannot use it. It made: {}",
            agent.name(),
            names.join(", ")
        );
    }
    Ok(())
}

/// Moves the sign-in to the home that jobs use, where conversations stay.
pub(super) fn take_sign_in(agent: Agent, from_home: &Path, home: &Path) -> Result<()> {
    let (from, to) = (agent.state(from_home), agent.state(home));
    make_state(&to, home)?;
    fs::set_permissions(home, private_folder())?;
    let account = |home: &Path| (agent == Agent::Claude).then(|| home.join(".claude.json"));
    // Those of the account from before.
    clear(&to, |entry, is_dir| {
        Ok(is_dir || !(agent.is_sign_in(&entry.file_name()) || Some(entry.path()) == account(&to)))
    })?;
    let account = account(&from).filter(|path| path.is_file());
    for path in agent.sign_in_files(from_home).into_iter().chain(account) {
        fs::rename(&path, to.join(path.file_name().expect("it is a file")))?;
    }
    Ok(())
}

/// A `PATH` on which `security` finds and takes nothing. Claude Code keeps its
/// sign-in in its home when the keychain refuses it, but takes a tool that
/// does not start at all for a passing failure, and then saves nothing.
fn without_keychain_tool(temporary: &Path) -> Result<std::ffi::OsString> {
    let folder = temporary.join("no-keychain");
    fs::create_dir_all(&folder)?;
    let tool = folder.join("security");
    // 44 is its answer for an item that does not exist.
    fs::write(
        &tool,
        "#!/bin/sh\ncase \"$1\" in find-*|delete-*) exit 44;; esac\nexit 1\n",
    )?;
    fs::set_permissions(&tool, private_folder())?;
    let path = env::var_os("PATH").unwrap_or_default();
    Ok(env::join_paths(
        std::iter::once(folder).chain(env::split_paths(&path)),
    )?)
}

/// Short, because sockets are made there and their paths are limited.
pub(super) fn temporary_folder() -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix("tachyon-")
        .tempdir_in("/tmp")?)
}

fn private_folder() -> fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    fs::Permissions::from_mode(0o700)
}
