//! Where a job runs. This is the one place that knows it: the host itself,
//! so the job has the person's own toolchain, under `sandbox-exec` on macOS
//! and under `bwrap` (bubblewrap) on Linux, such as a VM of the person's own.
//!
//! The job reads the machine and uses the network. It writes only to its own
//! folder, its temporary folder and the build caches. Places that another
//! program later runs or trusts (`~/.cargo/bin`, pi's settings and
//! extensions, shell profiles) are not among them. Ways to have a program
//! outside the sandbox act for the job, and the credentials that could
//! publish something, are closed too.

use anyhow::{bail, Context, Result};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use tokio::process::Command;

pub(super) const PROGRAM: &str = if cfg!(target_os = "macos") {
    "/usr/bin/sandbox-exec"
} else {
    "/usr/bin/bwrap"
};

/// Caches below the home directory that builds share between jobs on Linux.
const LINUX_CACHES: &[&str] = &[
    ".npm/_cacache",
    ".npm/_logs",
    ".cache/go-build",
    ".cache/node",
    ".cache/pip",
    ".cache/pnpm",
    ".cache/rustc-slot",
    ".cache/sccache",
    ".cache/uv",
    ".local/share/pnpm/store",
];

/// Settings of pi that the owner may make in the worker's own home of pi.
/// They exist before a job starts, so that it cannot be the one to make them.
const PI_SETTINGS: &[&str] = &["settings.json", "models.json"];

/// The same caches on macOS.
const CACHES: &[&str] = &[
    ".npm/_cacache",
    ".npm/_logs",
    // Where compilers of large crates wait for their turn.
    ".cache/rustc-slot",
    ".cache/uv",
    "Library/pnpm/store",
    "Library/Caches/Mozilla.sccache",
    "Library/Caches/go-build",
    "Library/Caches/pnpm",
    "Library/Caches/pip",
    "Library/Caches/node",
];

/// Credentials and private data a job has no use for.
const PRIVATE: &[&str] = &[
    ".aws",
    ".azure",
    ".claude",
    ".claude.json",
    ".codex",
    ".config/gcloud",
    ".config/gh",
    // The CLI's own sign-in, here and below "Library".
    ".config/tachyon",
    ".docker/config.json",
    ".gemini",
    ".git-credentials",
    ".gnupg",
    ".kube",
    ".netrc",
    ".ssh",
    ".tachyon",
    ".zsh_history",
    ".bash_history",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Firefox",
    "Library/Application Support/tachyon",
    "Library/Cookies",
    "Library/Keychains",
    "Library/Mail",
    "Library/Messages",
    "Library/Safari",
];

/// On Linux also the pi of the owner: a job has the worker's.
const LINUX_PRIVATE: &[&str] = &[".pi", ".pi-rs"];

/// They act outside the sandbox for whoever starts them.
const ESCAPES: &[&str] = &[
    "/bin/launchctl",
    "/usr/bin/at",
    "/usr/bin/crontab",
    "/usr/bin/open",
    "/usr/bin/osascript",
    "/usr/bin/security",
];

#[derive(Debug, Clone)]
pub(super) struct Places {
    pub home: PathBuf,
    pub cargo_home: PathBuf,
    /// Pi's home. The job may renew the sign-in there and nothing else. On
    /// Linux the worker has one of its own, see [`mounts`].
    pub pi_home: PathBuf,
    /// Whether the job runs pi. Another agent has no use for its home.
    pub uses_pi: bool,
    /// Credentials that the environment puts elsewhere than [`PRIVATE`].
    pub private: Vec<PathBuf>,
    /// Further folders the owner opened with `--allow-write`.
    pub extra: Vec<PathBuf>,
}

pub(super) fn check(program: &Path) -> Result<()> {
    if !program.is_file() {
        bail!(
            "Your own worker cannot hold its jobs: {} is missing{}",
            program.display(),
            if is_bubblewrap(program) {
                "; install bubblewrap"
            } else {
                ""
            }
        );
    }
    if is_bubblewrap(program) {
        has_own_proc(program)?;
    }
    Ok(())
}

/// Whether the job can have a `/proc` of its own. A container that hides part of `/proc`, as
/// Kubernetes does, refuses a new one. There the job keeps the machine's, for
/// reading. It then sees the names and arguments of the worker's other
/// processes, but not their environment, memory, files or folders: the kernel
/// closes those to another user namespace, which is tried here.
fn has_own_proc(program: &Path) -> Result<bool> {
    let try_with = |mounts: &[&str], line: &str| {
        std::process::Command::new(program)
            .args(NAMESPACES)
            .args(["--ro-bind", "/", "/", "--dev", "/dev"])
            .args(mounts)
            .args(["--", "/bin/sh", "-c", line, "sh"])
            .arg(std::process::id().to_string())
            .output()
            .with_context(|| format!("failed to start {}", program.display()))
    };
    let own = try_with(&["--proc", "/proc"], "test -e /proc/self")?;
    if own.status.success() {
        return Ok(true);
    }
    let shared = try_with(
        &[],
        "test -e /proc/self && ! cat /proc/$1/environ && ! ls /proc/$1/root/",
    )?;
    if shared.status.success() {
        return Ok(false);
    }
    bail!(
        "bubblewrap does not work on this machine: {}",
        String::from_utf8_lossy(&own.stderr).trim()
    );
}

fn is_bubblewrap(program: &Path) -> bool {
    program.file_name() == Some(OsStr::new("bwrap"))
}

/// The job reaches only its own processes, and ends with the worker.
const NAMESPACES: &[&str] = &[
    "--die-with-parent",
    "--unshare-user",
    "--unshare-pid",
    "--unshare-ipc",
    // Otherwise a worker run by root gives the job the power to unmount.
    "--cap-drop",
    "ALL",
    // Without it a job could type into the worker's terminal.
    "--new-session",
];

/// `arguments` in the sandbox, with `work` as its folder. `folders` and
/// `places` must exist already: the sandbox compares resolved paths.
pub(super) fn command<S: AsRef<OsStr>>(
    program: &Path,
    places: &Places,
    work: &Path,
    folders: &[&Path],
    temporary: &Path,
    arguments: impl IntoIterator<Item = S>,
) -> Result<Command> {
    let mut command = Command::new(program);
    if is_bubblewrap(program) {
        command
            .args(mounts(places, folders, temporary, has_own_proc(program)?)?)
            .arg("--");
        if places.uses_pi {
            command.env("PI_RS_HOME", &places.pi_home);
        }
    } else {
        command.arg("-p").arg(profile(places, folders, temporary)?);
    }
    command.args(arguments).current_dir(work);
    for (key, _) in env::vars_os() {
        if is_private(&key.to_string_lossy()) {
            command.env_remove(key);
        }
    }
    command
        .env("TMPDIR", temporary)
        .env("GIT_TERMINAL_PROMPT", "0")
        // The clone is new to mise, which would otherwise stop to ask.
        .env("MISE_TRUSTED_CONFIG_PATHS", work)
        // It records the clone's settings and fails where it cannot. What a
        // job has it trust must not last, so each has a record of its own.
        .env("MISE_STATE_DIR", temporary.join("mise"));
    Ok(command)
}

/// Pi's own provider keys stay: they are how it calls its model.
fn is_private(key: &str) -> bool {
    ["TACHYON_", "GITHUB_", "GH_", "GIT_", "AWS_SE", "SSH_"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

fn quoted(path: &Path) -> Result<String> {
    // The sandbox matches the path behind every symbolic link.
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    match path.to_str() {
        Some(text) if path.is_absolute() && !text.chars().any(char::is_control) => Ok(format!(
            "\"{}\"",
            text.replace('\\', "\\\\").replace('"', "\\\"")
        )),
        _ => bail!("{} cannot be named in the sandbox", path.display()),
    }
}

/// What the job sees of the machine on Linux. Later mounts cover earlier
/// ones. Unlike a rule, a mount needs its place to exist.
fn mounts(
    places: &Places,
    folders: &[&Path],
    temporary: &Path,
    own_proc: bool,
) -> Result<Vec<OsString>> {
    let mut all: Vec<OsString> = NAMESPACES.iter().map(OsString::from).collect();
    let mut mount = |kind: &str, paths: &[&Path]| {
        all.push(kind.into());
        all.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
    };
    let root = Path::new("/");
    mount("--ro-bind", &[root, root]);
    mount("--dev", &[Path::new("/dev")]);
    if own_proc {
        mount("--proc", &[Path::new("/proc")]);
    }
    // Programs that act for whoever reaches their socket listen in these
    // (Docker, ssh-agent, D-Bus), and other jobs have their folders there.
    // A socket elsewhere stays in reach: bubblewrap has no rule for them.
    for path in ["/tmp", "/var/tmp", "/run"] {
        if Path::new(path).is_dir() {
            mount("--tmpfs", &[&Path::new(path).canonicalize()?]);
        }
    }
    if let Ok(names) = Path::new("/etc/resolv.conf").canonicalize() {
        if names.starts_with("/run") {
            mount("--ro-bind", &[&names, &names]);
        }
    }

    let mut open: Vec<PathBuf> = LINUX_CACHES
        .iter()
        .map(|name| places.home.join(name))
        .chain(["registry", "git"].map(|name| places.cargo_home.join(name)))
        .collect();
    for path in &open {
        create_dir_all(path)?;
    }
    for name in [".package-cache", ".package-cache-mutate", ".global-cache"] {
        let path = places.cargo_home.join(name);
        ensure_file(&path, "")?;
        open.push(path);
    }
    open.extend(places.extra.iter().cloned());
    for path in &open {
        let path = resolved(path)?;
        mount("--bind", &[&path, &path]);
    }

    let private = PRIVATE.iter().chain(LINUX_PRIVATE);
    for path in private
        .map(|name| places.home.join(name))
        .chain(places.private.iter().cloned())
    {
        // A missing one cannot appear: the folder above it is closed.
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        if path.is_dir() {
            mount("--tmpfs", &[&path]);
        } else {
            mount("--ro-bind", &[Path::new("/dev/null"), &path]);
        }
    }
    for path in folders.iter().copied().chain([temporary]) {
        let path = resolved(path)?;
        mount("--bind", &[&path, &path]);
    }

    if !places.uses_pi {
        // It is below `.tachyon`, which is closed.
        return Ok(all);
    }
    // Pi replaces its sign-in with a new file next to it, so the folder must
    // be open, and a mount cannot tell the names in it apart. That is why
    // the worker has a home of pi of its own: no pi outside the sandbox
    // loads what a job leaves there, and the next job does not find it.
    clean_pi_home(&places.pi_home)?;
    let pi_home = resolved(&places.pi_home)?;
    mount("--bind", &[&pi_home, &pi_home]);
    for name in PI_SETTINGS {
        let path = pi_home.join(name);
        mount("--ro-bind", &[&path, &path]);
    }
    Ok(all)
}

/// Leaves the sign-in and the owner's settings in the worker's home of pi.
fn clean_pi_home(pi_home: &Path) -> Result<()> {
    create_dir_all(pi_home)?;
    for entry in fs::read_dir(pi_home)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_sign_in(&name) || PI_SETTINGS.contains(&name.as_ref()) {
            continue;
        }
        let removed = if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())
        } else {
            fs::remove_file(entry.path())
        };
        removed.with_context(|| format!("failed to remove {}", entry.path().display()))?;
    }
    for name in PI_SETTINGS {
        ensure_file(&pi_home.join(name), "{}")?;
    }
    Ok(())
}

fn resolved(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("{} cannot be given to the sandbox", path.display()))
}

fn create_dir_all(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("failed to create {}", path.display()))
}

fn ensure_file(path: &Path, content: &str) -> Result<()> {
    if !path.exists() {
        fs::write(path, content).with_context(|| format!("failed to create {}", path.display()))?;
    }
    Ok(())
}

/// What pi writes to renew its sign-in, as in [`profile`].
fn is_sign_in(name: &str) -> bool {
    let Some((stem, rest)) = name.split_once('.') else {
        return false;
    };
    let kind = stem.strip_prefix("chatgpt-").unwrap_or_default();
    let named = stem == "auth" || !kind.is_empty() && kind.chars().all(|c| c.is_ascii_lowercase());
    named && (rest.starts_with("json") || rest.starts_with("lock"))
        || name.starts_with(".pi-rs-auth-")
        || name.starts_with(".tmp")
}

/// The rules for macOS that close only the keychain. See
/// [`super::agents::sign_in`].
pub(super) fn without_keychain() -> Result<String> {
    let home = dirs::home_dir().context("home directory is not known")?;
    Ok(format!(
        "(version 1)\n(allow default)\n\
         (deny file-read* file-write* (subpath {}))\n\
         (deny process-exec (literal \"/usr/bin/security\"))\n",
        quoted(&home.join("Library/Keychains"))?
    ))
}

/// The rules for macOS. Later ones win over earlier ones.
fn profile(places: &Places, folders: &[&Path], temporary: &Path) -> Result<String> {
    let mut text = String::from(
        "(version 1)\n(allow default)\n\
         (deny signal)\n(allow signal (target same-sandbox))\n\
         (deny appleevent-send)\n(deny lsopen)\n(deny job-creation)\n\
         (deny file-write*)\n\
         (allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") \
         (literal \"/dev/tty\") (literal \"/dev/ptmx\") (literal \"/dev/dtracehelper\") \
         (subpath \"/dev/fd\") (regex #\"^/dev/ttys[0-9]+$\"))\n",
    );
    let caches = CACHES.iter().map(|name| places.home.join(name));
    let cargo = ["registry", "git"].map(|name| places.cargo_home.join(name));
    for path in folders
        .iter()
        .map(|path| path.to_path_buf())
        .chain([temporary.to_path_buf()])
        .chain(caches)
        .chain(cargo)
        .chain(places.extra.iter().cloned())
    {
        writeln!(text, "(allow file-write* (subpath {}))", quoted(&path)?)?;
    }
    for name in [".package-cache", ".package-cache-mutate", ".global-cache"] {
        let path = places.cargo_home.join(name);
        writeln!(text, "(allow file-write* (literal {}))", quoted(&path)?)?;
    }
    // Pi renews its sign-in through a lock and a new file next to it.
    let pi_home = quoted(&places.pi_home)?;
    if places.uses_pi {
        writeln!(
            text,
            "(allow file-write* (require-all (subpath {pi_home}) \
             (regex #\"/((auth|chatgpt-[a-z]+)\\.(json|lock)[^/]*|\\.pi-rs-auth-[^/]*(/.*)?|\\.tmp[^/]*)$\")))"
        )?;
    } else {
        writeln!(text, "(deny file-read* file-write* (subpath {pi_home}))")?;
    }
    for path in PRIVATE
        .iter()
        .map(|name| places.home.join(name))
        .chain(places.private.iter().cloned())
    {
        let path = quoted(&path)?;
        writeln!(text, "(deny file-read* file-write* (subpath {path}))")?;
    }
    // The job's own folder is below `.tachyon`. Resolving its path looks at
    // every folder above it.
    let worker = quoted(&places.home.join(".tachyon"))?;
    writeln!(text, "(allow file-read-metadata (subpath {worker}))")?;
    for path in folders {
        writeln!(
            text,
            "(allow file-read* file-write* (subpath {}))",
            quoted(path)?
        )?;
    }
    for path in ESCAPES {
        writeln!(text, "(deny process-exec (literal \"{path}\"))")?;
    }
    // A program that listens on a local socket (Docker, ssh-agent, a
    // compiler cache) does for its caller what the sandbox forbids. Name
    // lookup needs its own.
    text.push_str(
        "(deny network-outbound (remote unix-socket))\n\
         (allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n",
    );
    for path in folders.iter().copied().chain([temporary]) {
        writeln!(
            text,
            "(allow network-outbound (remote unix-socket (subpath {})))",
            quoted(path)?
        )?;
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(home: &Path) -> Places {
        Places {
            home: home.into(),
            cargo_home: home.join(".cargo"),
            pi_home: home.join(".pi-rs"),
            uses_pi: true,
            private: vec![],
            extra: vec![home.join("models")],
        }
    }

    #[test]
    fn writes_are_closed_except_for_the_job_and_the_caches() {
        let home = Path::new("/Users/me");
        let job = home.join(".tachyon/own-worker/w/workspaces/1/work");
        let text = profile(&places(home), &[&job], Path::new("/tmp/x")).unwrap();
        let open: Vec<&str> = text
            .lines()
            .skip_while(|line| *line != "(deny file-write*)")
            .filter_map(|line| line.strip_prefix("(allow file-write* (subpath \""))
            .collect();
        assert!(open.iter().any(|line| line.contains("workspaces/1/work")));
        assert!(open.iter().any(|line| line.contains("/models")));
        for trusted in ["/Users/me\"", "/.cargo\"", "/.pi-rs\"", "/.cargo/bin\""] {
            assert!(!open.iter().any(|line| line.contains(trusted)), "{trusted}");
        }
        // The worker's sign-in is closed, and the job below it open again.
        let closed = text
            .find("file-read* file-write* (subpath \"/Users/me/.tachyon\"")
            .unwrap();
        let reopened = text.rfind("workspaces/1/work").unwrap();
        assert!(closed < reopened);
    }

    #[test]
    fn pi_can_renew_its_sign_in_and_nothing_else_there() {
        for name in [
            "auth.json",
            "auth.json.lock",
            "auth.lock",
            "chatgpt-refresh.lock",
            "chatgpt-sessions.json",
            "chatgpt-sessions.lock",
            ".pi-rs-auth-lock-x",
            ".tmpAb12",
        ] {
            assert!(is_sign_in(name), "{name}");
        }
        for name in [
            "settings.json",
            "models.json",
            "extensions",
            "authx.json",
            "chatgpt-.json",
        ] {
            assert!(!is_sign_in(name), "{name}");
        }
        let home = Path::new("/Users/me");
        let text = profile(&places(home), &[], Path::new("/tmp/x")).unwrap();
        assert!(
            text.contains(r"(auth|chatgpt-[a-z]+)\.(json|lock)[^/]*"),
            "{text}"
        );
    }

    #[test]
    fn a_path_cannot_add_a_rule() {
        let home = Path::new("/Users/a\"b\\c");
        let text = profile(&places(home), &[], Path::new("/tmp/x")).unwrap();
        assert!(text.contains(r#"/Users/a\"b\\c/.cargo/registry"#));
        assert!(profile(&places(Path::new("/Users/a\nb")), &[], Path::new("/tmp")).is_err());
        assert!(profile(&places(Path::new("home")), &[], Path::new("/tmp")).is_err());
    }

    #[test]
    fn publishing_credentials_do_not_reach_the_job() {
        for key in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "TACHYON_API_KEY",
            "SSH_AUTH_SOCK",
            "GIT_DIR",
        ] {
            assert!(is_private(key), "{key}");
        }
        for key in ["PATH", "HOME", "FIREWORKS_API_KEY", "CARGO_HOME"] {
            assert!(!is_private(key), "{key}");
        }
    }
}
