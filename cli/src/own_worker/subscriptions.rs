//! How much is left of the subscriptions this machine is signed in to.
//!
//! Each service's own command line tool answers, without asking a model. The
//! worker passes on only what remains and when it resets: it never reads the
//! sign-in, and what else the tool prints stays here. Tachyon Cloud says in
//! its answer to a heartbeat whether it wants the numbers.

use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout};

const EVERY: Duration = Duration::from_secs(5 * 60);
/// The tools need a few seconds, but much longer while a job builds beside them.
const TIMEOUT: Duration = Duration::from_secs(90);
const MAX_LIMITS: usize = 16;

/// One subscription. `limits` is empty when the tool is here but did not say.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Balance {
    service: &'static str,
    checked_at: String,
    limits: Vec<Limit>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Limit {
    /// The models that share the limit, when the service has several.
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_minutes: Option<u32>,
    remaining_percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    resets_at: Option<String>,
}

/// The latest numbers, read beside the jobs so that a slow tool delays none.
#[derive(Default)]
pub(super) struct Watch {
    latest: Option<Vec<Balance>>,
    reading: JoinSet<Vec<Balance>>,
    started: Option<std::time::Instant>,
}

impl Watch {
    /// What the next heartbeat reports.
    pub(super) fn latest(&mut self) -> Option<&[Balance]> {
        while let Some(read) = self.reading.try_join_next() {
            self.latest = read.ok();
        }
        self.latest.as_deref()
    }

    /// `wanted` is the cloud's answer to the last heartbeat.
    pub(super) fn follow(&mut self, wanted: bool, settings: &Arc<Settings>) {
        if !wanted {
            *self = Self::default();
            return;
        }
        let due = self.started.is_none_or(|at| at.elapsed() >= EVERY);
        if due && self.reading.is_empty() {
            self.started = Some(std::time::Instant::now());
            let settings = settings.clone();
            let before = self.latest.clone().unwrap_or_default();
            self.reading
                .spawn(async move { read(&settings, &before).await });
        }
    }
}

/// `before` is what the last reading found.
async fn read(settings: &Settings, before: &[Balance]) -> Vec<Balance> {
    let (chatgpt, google) = tokio::join!(
        balance("chatgpt", &settings.codex, chatgpt(settings), before),
        balance("google_ai", &settings.agy, google_ai(settings), before),
    );
    chatgpt.into_iter().chain(google).collect()
}

/// `None` when the service's tool is not installed. When it does not say, the
/// numbers from before stay, with the time they were read.
async fn balance(
    service: &'static str,
    program: &Path,
    limits: impl std::future::Future<Output = Result<Vec<Limit>>>,
    before: &[Balance],
) -> Option<Balance> {
    if !installed(program) {
        return None;
    }
    let why = match tokio::time::timeout(TIMEOUT, limits).await {
        Ok(Ok(limits)) => {
            return Some(Balance {
                service,
                checked_at: chrono::Utc::now().to_rfc3339(),
                limits,
            })
        }
        // The tool's own words may name the account, so they are not logged.
        Ok(Err(_)) => "its tool failed or gave no usable answer".to_string(),
        Err(_) => format!("its tool took over {} seconds", TIMEOUT.as_secs()),
    };
    let now = chrono::Utc::now().to_rfc3339();
    eprintln!("{now} Could not read what is left of {service}: {why}");
    let known = before.iter().find(|known| known.service == service);
    Some(known.cloned().unwrap_or(Balance {
        service,
        checked_at: now,
        limits: vec![],
    }))
}

pub(super) fn installed(program: &Path) -> bool {
    if program.components().count() > 1 {
        return program.is_file();
    }
    env::var_os("PATH")
        .is_some_and(|paths| env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

fn limit(
    group: Option<String>,
    window_minutes: Option<u32>,
    remaining_percent: f64,
    resets_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Limit> {
    if !remaining_percent.is_finite() {
        bail!("the remaining share is not a number");
    }
    Ok(Limit {
        group: group.map(|name| name.chars().take(64).collect()),
        window_minutes,
        remaining_percent: (remaining_percent.clamp(0.0, 100.0) * 10.0).round() / 10.0,
        resets_at: resets_at.map(|at| at.to_rfc3339()),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateLimits {
    primary: Option<RateWindow>,
    secondary: Option<RateWindow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateWindow {
    used_percent: f64,
    window_duration_mins: Option<u32>,
    resets_at: Option<i64>,
}

/// Notifications come in between the answers, without an id.
async fn call(
    input: &mut ChildStdin,
    lines: &mut Lines<BufReader<ChildStdout>>,
    request: &Value,
) -> Result<Value> {
    input.write_all(format!("{request}\n").as_bytes()).await?;
    while let Some(line) = lines.next_line().await? {
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message["id"] == request["id"] && message.get("method").is_none() {
            return match message.get_mut("result") {
                Some(result) => Ok(result.take()),
                None => bail!("codex refused the request"),
            };
        }
    }
    bail!("codex ended early")
}

/// Asks `codex app-server`, the interface Codex gives to other programs.
/// `for_jobs` asks the one that jobs use, not the owner's own.
pub(super) async fn ask_codex(
    settings: &Settings,
    for_jobs: bool,
    method: &str,
    params: Option<Value>,
) -> Result<Value> {
    let temporary = agents::temporary_folder()?;
    let mut server = if for_jobs {
        agents::Agent::Codex.command(settings, temporary.path(), &["app-server"])?
    } else {
        let mut server = Command::new(&settings.codex);
        server.arg("app-server").current_dir(&settings.places.home);
        server
    };
    let mut server = server
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("failed to start codex")?;
    let mut input = server.stdin.take().context("codex has no input")?;
    let output = server.stdout.take().context("codex has no output")?;
    let mut lines = BufReader::new(output).lines();

    let hello = json!({ "id": 1, "method": "initialize", "params": { "clientInfo": {
        "name": "tachyon_own_worker",
        "title": "Tachyon own worker",
        "version": env!("CARGO_PKG_VERSION"),
    }}});
    call(&mut input, &mut lines, &hello).await?;
    input.write_all(b"{\"method\":\"initialized\"}\n").await?;
    let mut question = json!({ "id": 2, "method": method });
    if let Some(params) = params {
        question["params"] = params;
    }
    let answer = call(&mut input, &mut lines, &question).await?;
    // The end of its input stops the server, also behind a wrapper script.
    drop(input);
    let _ = tokio::time::timeout(Duration::from_secs(3), server.wait()).await;
    Ok(answer)
}

async fn chatgpt(settings: &Settings) -> Result<Vec<Limit>> {
    let mut answer = ask_codex(settings, false, "account/rateLimits/read", None).await?;
    let limits: RateLimits = serde_json::from_value(answer["rateLimits"].take())
        .context("codex answered in an unknown form")?;
    [limits.primary, limits.secondary]
        .into_iter()
        .flatten()
        .map(|window| {
            limit(
                None,
                window.window_duration_mins,
                100.0 - window.used_percent,
                window
                    .resets_at
                    .and_then(|at| chrono::DateTime::from_timestamp(at, 0)),
            )
        })
        .collect()
}

#[derive(Deserialize)]
struct AgyGroup {
    name: String,
    buckets: Vec<AgyBucket>,
}

#[derive(Deserialize)]
struct AgyBucket {
    window: Option<String>,
    remaining_fraction: f64,
    /// Left out while nothing of the limit is used.
    reset_time: Option<chrono::DateTime<chrono::Utc>>,
}

/// Asks the unmodified Antigravity CLI.
async fn google_ai(settings: &Settings) -> Result<Vec<Limit>> {
    let printed = output(
        Command::new(&settings.agy)
            .args(["usage", "--json"])
            .current_dir(&settings.places.home),
    )
    .await?;
    let mut printed: Value = serde_json::from_str(&printed)?;
    let groups: Vec<AgyGroup> = serde_json::from_value(printed["command"]["data"]["groups"].take())
        .context("agy answered in an unknown form")?;
    groups
        .into_iter()
        .flat_map(|group| {
            let name = group.name;
            group
                .buckets
                .into_iter()
                .map(move |bucket| (name.clone(), bucket))
        })
        .take(MAX_LIMITS)
        .map(|(name, bucket)| {
            limit(
                Some(name),
                match bucket.window.as_deref() {
                    Some("weekly") => Some(7 * 24 * 60),
                    Some("5h") => Some(5 * 60),
                    _ => None,
                },
                bucket.remaining_fraction * 100.0,
                bucket.reset_time,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests;
