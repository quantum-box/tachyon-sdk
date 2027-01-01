//! One turn of pi: its command line, its events, and its end.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

use super::{clip, models::PiModel, sandbox, Settings, TEXT_BYTES};

/// Events kept for the job's page. The API refuses more than 1 MiB.
const EVENT_LIMIT: usize = 300;
const EVENT_BYTES: usize = 256 * 1024;
const TOOL_BYTES: usize = 2000;

const INSTRUCTIONS: &str = "\
You work alone in a fresh clone of the repository; nobody answers questions \
while you work. Decide what is needed, make the change, and run the checks \
that the repository asks for. You can write only in this folder, in $TMPDIR \
and in the build caches. Leave your changes in the working tree: do not \
commit, push or open a pull request, the machine does all of that after you \
end. When the request asks for a pull request, that is how it gets one: do \
not try it, and do not call it missing. \
End with a short summary, in the language of the request, of what you \
changed, what you checked and what is left. Write the last line of it as \
`Title: ` and a title of at most 70 characters for the pull request, in the \
style of the titles in `git log`.";

#[derive(Debug, Default)]
pub(super) struct Turn {
    pub answer: String,
    pub events: Vec<Value>,
    error: Option<String>,
    ended: bool,
    bytes: usize,
}

/// An event in the form the Coding Job pages and Bots read.
fn item(item: Value) -> Value {
    json!({
        "event_type": "codex.item.completed",
        "payload": { "method": "item/completed", "params": { "item": item } },
    })
}

fn texts(content: &Value) -> String {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect()
}

impl Turn {
    /// Takes one line of `pi --mode json`.
    pub fn read(&mut self, line: &str) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match event["type"].as_str().unwrap_or_default() {
            "message_end" if event["message"]["role"] == "assistant" => {
                let message = &event["message"];
                // A later message means that pi tried again and got through.
                self.error = (message["stopReason"] == "error").then(|| {
                    message["errorMessage"]
                        .as_str()
                        .unwrap_or("the model failed")
                        .to_string()
                });
                let text = texts(&message["content"]);
                if !text.is_empty() {
                    self.answer = clip(&text, TEXT_BYTES);
                    let id = format!("message-{}", self.events.len());
                    self.keep(item(
                        json!({ "type": "agentMessage", "id": id, "text": self.answer }),
                    ));
                }
            }
            "tool_execution_end" => self.keep(item(json!({
                "type": "toolCall",
                "id": event["toolCallId"],
                "name": event["toolName"],
                "status": if event["isError"] == true { "error" } else { "completed" },
                "text": clip(&texts(&event["result"]["content"]), TOOL_BYTES),
            }))),
            "auto_retry_end" if event["success"] == false => {
                self.error = event["finalError"].as_str().map(str::to_string);
            }
            "agent_end" => self.ended = event["success"] == true,
            _ => {}
        }
    }

    fn keep(&mut self, event: Value) {
        self.bytes += event.to_string().len();
        self.events.push(event);
        while self.events.len() > EVENT_LIMIT || self.bytes > EVENT_BYTES {
            let dropped = self.events.remove(0);
            self.bytes = self.bytes.saturating_sub(dropped.to_string().len());
        }
    }
}

/// What the person is told last. Readers take the last event for it.
pub(super) fn closing(mut events: Vec<Value>, answer: &str) -> Vec<Value> {
    let kind = "/payload/params/item/type";
    if events
        .last()
        .is_some_and(|last| last.pointer(kind) == Some(&json!("agentMessage")))
    {
        events.pop();
    }
    events.push(item(
        json!({ "type": "agentMessage", "id": "answer", "text": answer }),
    ));
    events
}

/// The conversation in a session file, which its first line names.
pub(super) fn session_id(session: &Path) -> Option<String> {
    use std::io::BufRead;
    let mut line = String::new();
    std::io::BufReader::new(std::fs::File::open(session).ok()?)
        .read_line(&mut line)
        .ok()?;
    let header: Value = serde_json::from_str(&line).ok()?;
    header["event"]["session_id"].as_str().map(str::to_string)
}

/// Ends everything the job started, also when its task is dropped.
struct Group(Option<u32>);

impl Drop for Group {
    fn drop(&mut self) {
        let Some(id) = self.0.and_then(|id| i32::try_from(id).ok()) else {
            return;
        };
        // SAFETY: only sends signals to the group this worker created.
        unsafe {
            if libc::killpg(id, libc::SIGTERM) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(300));
                libc::killpg(id, libc::SIGKILL);
            }
        }
    }
}

fn arguments(model: &PiModel, session: &Path, prompt: &str) -> Vec<String> {
    let mut arguments: Vec<String> = [
        "--offline",
        "--session",
        &session.to_string_lossy(),
        // The repository's own pi settings stay unused. So do the person's
        // connections to other services, and their extensions: some talk
        // to the pi conversations that run outside the sandbox.
        "--no-approve",
        "--no-extensions",
        "--no-mcp",
        "--append-system-prompt",
        INSTRUCTIONS,
    ]
    .map(String::from)
    .to_vec();
    for (name, value) in [("--provider", &model.provider), ("--model", &model.model)] {
        if let Some(value) = value {
            arguments.extend([name.to_string(), value.clone()]);
        }
    }
    // After `--` a prompt that starts with `-` is not an option.
    arguments.extend(["--mode", "json", "--", prompt].map(String::from));
    arguments
}

/// Runs pi in the sandbox on `work`. `session` is the conversation's file,
/// and `key` the model's when pi cannot get it by itself there.
pub(super) async fn run(
    settings: &Settings,
    model: &PiModel,
    prompt: &str,
    work: &Path,
    session: &Path,
    key: Option<&str>,
) -> Result<Turn> {
    let sessions = session.parent().expect("the session is in a folder");
    // Short, because sockets are made there and their paths are limited.
    let temporary = tempfile::Builder::new()
        .prefix("tachyon-")
        .tempdir_in("/tmp")?;
    let program = settings.pi.to_string_lossy().into_owned();
    let mut command = sandbox::command(
        &settings.sandbox,
        &settings.places,
        work,
        &[work, sessions],
        temporary.path(),
        std::iter::once(program).chain(arguments(model, session, prompt)),
    )?;
    if let Some(key) = key {
        // Not an argument: every program on the machine can list those.
        command.env("PI_RS_MODEL_TOKEN", key);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .context("failed to start pi")?;
    let group = Group(child.id());
    stay_awake(child.id());
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let mut stderr = child.stderr.take().expect("stderr is piped");

    let read = async {
        let mut turn = Turn::default();
        let mut line = Vec::new();
        loop {
            line.clear();
            if stdout.read_until(b'\n', &mut line).await? == 0 {
                return Ok::<_, std::io::Error>(turn);
            }
            turn.read(&String::from_utf8_lossy(&line));
        }
    };
    let complain = async {
        let mut tail = Vec::new();
        let mut chunk = [0_u8; 8192];
        while let Ok(read) = stderr.read(&mut chunk).await {
            if read == 0 {
                break;
            }
            tail.extend_from_slice(&chunk[..read]);
            let extra = tail.len().saturating_sub(4096);
            tail.drain(..extra);
        }
        String::from_utf8_lossy(&tail).trim().to_string()
    };
    // A server the job left running holds the pipes open. Pi's own end is
    // the end of the turn, so what is left gets a moment and is stopped.
    let ended = async {
        let status = child.wait().await;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        drop(group);
        status
    };
    let (turn, stderr, status) = tokio::join!(read, complain, ended);
    let turn = turn.context("failed to read pi")?;
    let status = status?;
    if let Some(error) = &turn.error {
        bail!("pi failed: {error}");
    }
    if !status.success() {
        bail!("pi failed: {stderr}");
    }
    if !turn.ended {
        return Err(anyhow!("pi stopped before the end of its turn"));
    }
    Ok(turn)
}

/// A Mac on battery sleeps after a minute without input.
fn stay_awake(process: Option<u32>) {
    if let (true, Some(process)) = (cfg!(target_os = "macos"), process) {
        let _ = tokio::process::Command::new("/usr/bin/caffeinate")
            .args(["-i", "-w", &process.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}
