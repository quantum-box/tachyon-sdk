//! One turn of an agent: its command line, its events, and its end.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

use super::agents::{temporary_folder, Agent};
use super::models::{PiModel, Runner};
use super::{clip, sandbox, Settings, TEXT_BYTES};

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
    /// What the agent calls the conversation. Pi writes it to its file.
    session: Option<String>,
    /// Names of the tools that run.
    calls: std::collections::HashMap<String, String>,
    /// Text that is still being written.
    writing: String,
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
                self.say(&texts(&message["content"]));
            }
            "tool_execution_end" => self.used(
                &event["toolCallId"],
                &event["toolName"],
                event["isError"] == true,
                &texts(&event["result"]["content"]),
            ),
            "auto_retry_end" if event["success"] == false => {
                self.error = event["finalError"].as_str().map(str::to_string);
            }
            "agent_end" => self.ended = event["success"] == true,
            _ => {}
        }
    }

    /// Takes one line of `codex exec --json`.
    fn read_codex(&mut self, event: &Value) {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        match event["type"].as_str().unwrap_or_default() {
            "thread.started" => self.session = event["thread_id"].as_str().map(str::to_string),
            "item.completed" => {
                let item = &event["item"];
                match item["type"].as_str().unwrap_or_default() {
                    "agent_message" => self.say(&text(&item["text"])),
                    "command_execution" => self.used(
                        &item["id"],
                        &json!("shell"),
                        item["exit_code"].as_i64().is_some_and(|code| code != 0),
                        &format!(
                            "$ {}\n{}",
                            text(&item["command"]),
                            text(&item["aggregated_output"])
                        ),
                    ),
                    "file_change" => {
                        let paths: Vec<String> = item["changes"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|change| text(&change["path"]))
                            .collect();
                        self.used(
                            &item["id"],
                            &json!("edit"),
                            item["status"] == "failed",
                            &paths.join("\n"),
                        );
                    }
                    _ => {}
                }
            }
            "turn.completed" => {
                self.error = None;
                self.ended = true;
            }
            "turn.failed" => self.fail(event["error"]["message"].as_str()),
            // It may try again after one.
            "error" => self.fail(event["message"].as_str()),
            _ => {}
        }
    }

    /// Takes one line of `claude --output-format stream-json`.
    fn read_claude(&mut self, event: &Value) {
        let parts = || event["message"]["content"].as_array().into_iter().flatten();
        // A subagent's own words are not the answer.
        let own = event["parent_tool_use_id"].is_null();
        match event["type"].as_str().unwrap_or_default() {
            "system" if event["subtype"] == "init" => {
                self.session = event["session_id"].as_str().map(str::to_string);
            }
            "assistant" if own => {
                self.say(&texts(&event["message"]["content"]));
                for part in parts().filter(|part| part["type"] == "tool_use") {
                    if let (Some(id), Some(name)) = (part["id"].as_str(), part["name"].as_str()) {
                        self.calls.insert(id.to_string(), name.to_string());
                    }
                }
            }
            "user" if own => {
                for part in parts().filter(|part| part["type"] == "tool_result") {
                    let id = part["tool_use_id"].as_str().unwrap_or_default();
                    let name = self.calls.remove(id).unwrap_or_else(|| "tool".into());
                    let text = match &part["content"] {
                        Value::String(text) => text.clone(),
                        content => texts(content),
                    };
                    self.used(
                        &part["tool_use_id"],
                        &json!(name),
                        part["is_error"] == true,
                        &text,
                    );
                }
            }
            "result" => {
                let text = event["result"].as_str();
                if event["is_error"] == true || event["subtype"] != "success" {
                    self.fail(text.or(event["subtype"].as_str()));
                } else {
                    if let Some(text) = text.filter(|text| !text.is_empty()) {
                        self.answer = clip(text, TEXT_BYTES);
                    }
                    self.error = None;
                    self.ended = true;
                }
            }
            _ => {}
        }
    }

    /// Takes one line of `agy --output-format stream-json`.
    fn read_antigravity(&mut self, event: &Value) {
        match event["event"].as_str().unwrap_or_default() {
            "init" => self.session = event["conversation_id"].as_str().map(str::to_string),
            "step_update" => {
                let step = &event["step_update"];
                // Those of a subagent name another conversation.
                let id = step["conversation_id"].as_str();
                if id.is_some() && self.session.is_some() && id != self.session.as_deref() {
                    return;
                }
                let done = step["state"] == "DONE";
                match step["step_type"].as_str().unwrap_or_default() {
                    "agent_response" => {
                        self.writing
                            .push_str(step["text_delta"].as_str().unwrap_or_default());
                        if done {
                            let text = std::mem::take(&mut self.writing);
                            self.say(text.trim());
                        }
                    }
                    "tool" if done => {
                        let info = &step["tool_info"];
                        let error = info["error"]["message"].as_str();
                        self.used(
                            &step["step_index"],
                            &step["tool_name"],
                            !info["error"].is_null(),
                            error.or(info["output"].as_str()).unwrap_or_default(),
                        );
                    }
                    _ => {}
                }
            }
            "result" => {
                let result = &event["result"];
                if result["status"] == "SUCCESS" {
                    let text = result["response"].as_str().unwrap_or_default().trim();
                    if !text.is_empty() {
                        self.answer = clip(text, TEXT_BYTES);
                    }
                    self.error = None;
                    self.ended = true;
                } else {
                    let error = result["error"].as_str().filter(|error| !error.is_empty());
                    self.fail(error.or(result["status"].as_str()));
                }
            }
            _ => {}
        }
    }

    fn read_as(&mut self, runner: &Runner, line: &str) {
        let agent = match runner {
            Runner::Pi(_) => return self.read(line),
            Runner::Agent(agent, _) => agent,
        };
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match agent {
            Agent::Codex => self.read_codex(&event),
            Agent::Claude => self.read_claude(&event),
            Agent::Antigravity => self.read_antigravity(&event),
        }
    }

    fn fail(&mut self, why: Option<&str>) {
        self.error = Some(why.unwrap_or("it gave no reason").to_string());
    }

    fn say(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.answer = clip(text, TEXT_BYTES);
        let id = format!("message-{}", self.events.len());
        self.keep(item(
            json!({ "type": "agentMessage", "id": id, "text": self.answer }),
        ));
    }

    fn used(&mut self, id: &Value, name: &Value, failed: bool, text: &str) {
        self.keep(item(json!({
            "type": "toolCall",
            "id": id,
            "name": name,
            "status": if failed { "error" } else { "completed" },
            "text": clip(text, TOOL_BYTES),
        })));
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
    header(session)?["event"]["session_id"]
        .as_str()
        .map(str::to_string)
}

fn header(session: &Path) -> Option<Value> {
    use std::io::BufRead;
    let mut line = String::new();
    std::io::BufReader::new(std::fs::File::open(session).ok()?)
        .read_line(&mut line)
        .ok()?;
    serde_json::from_str(&line).ok()
}

/// Notes the conversation of an agent other than pi as pi does its own. The
/// job cannot write there.
fn note_session(session: &Path, agent: &str, id: &str) -> Result<()> {
    let header = json!({ "event": { "type": "created", "session_id": id, "agent": agent } });
    std::fs::write(session, format!("{header}\n")).context("failed to record the conversation")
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

/// Runs the agent in the sandbox on `work`. `session` is the conversation's
/// file, and `key` the model's when pi cannot get it by itself there.
pub(super) async fn run(
    settings: &Settings,
    runner: &Runner,
    prompt: &str,
    work: &Path,
    session: &Path,
    key: Option<&str>,
) -> Result<Turn> {
    let sessions = session.parent().expect("the session is in a folder");
    let temporary = temporary_folder()?;
    let name = runner.name();
    let started = header(session);
    let with = started.as_ref().map(|header| &header["event"]["agent"]);
    let with = with.map(|with| with.as_str().unwrap_or("pi"));
    if let Some(with) = with.filter(|with| *with != name) {
        bail!("This work was started with {with}; start new work to use {name}");
    }
    let mut places = settings.places.clone();
    let (program, own, arguments) = match runner {
        Runner::Pi(model) => (
            settings.pi.as_path(),
            sessions.to_path_buf(),
            arguments(model, session, prompt),
        ),
        Runner::Agent(agent, model) => {
            places.uses_pi = false;
            let resumed = session_id(session);
            (
                agent.program(settings),
                agent.home(settings),
                agent.arguments(model, resumed.as_deref(), INSTRUCTIONS, prompt),
            )
        }
    };
    let mut command = sandbox::command(
        &settings.sandbox,
        &places,
        work,
        &[work, &own],
        temporary.path(),
        std::iter::once(program.to_string_lossy().into_owned()).chain(arguments),
    )?;
    if let Runner::Agent(agent, _) = runner {
        agent.prepare(&own, temporary.path(), &mut command)?;
    }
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
        .with_context(|| format!("failed to start {name}"))?;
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
                return Ok::<_, anyhow::Error>(turn);
            }
            let known = turn.session.is_some();
            turn.read_as(runner, &String::from_utf8_lossy(&line));
            if let (false, Some(id)) = (known, &turn.session) {
                // At once: a turn that is stopped can be continued too.
                note_session(session, name, id)?;
            }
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
    // A server the job left running holds the pipes open. The agent's own end
    // is the end of the turn, so what is left gets a moment and is stopped.
    let ended = async {
        let status = child.wait().await;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        drop(group);
        status
    };
    let (turn, stderr, status) = tokio::join!(read, complain, ended);
    let turn = turn.with_context(|| format!("failed to read {name}"))?;
    let status = status?;
    if let Some(error) = &turn.error {
        bail!("{name} failed: {error}");
    }
    if !status.success() {
        bail!("{name} failed: {stderr}");
    }
    if !turn.ended {
        return Err(anyhow!("{name} stopped before the end of its turn"));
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
