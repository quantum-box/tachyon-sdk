//! How pi signs in to its model: read here, on the outside of the sandbox.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::Path;
use tokio::process::Command;

use super::output;

/// Shorter values of the sign-in are not secrets (`null`, a mode name).
const SECRET_MIN_LEN: usize = 20;

fn read(pi_home: &Path, name: &str) -> Result<Value> {
    let path = pi_home.join(name);
    if !path.exists() {
        return Ok(Value::Null);
    }
    let content = std::fs::read(&path).with_context(|| format!("failed to read pi's {name}"))?;
    serde_json::from_slice(&content).with_context(|| format!("pi's {name} is not JSON"))
}

/// Whether pi is signed in to `provider`.
pub(super) fn has(pi_home: &Path, provider: &str) -> bool {
    read(pi_home, "auth.json").is_ok_and(|saved| saved[provider].is_object())
}

/// The model pi is set to.
pub(super) fn default_model(pi_home: &Path) -> Option<String> {
    let settings = read(pi_home, "settings.json").ok()?;
    settings["defaultModel"].as_str().map(str::to_string)
}

/// The programs that `auth.json` names for a key. A job can write that file,
/// so the worker starts only those that were in it when it began.
pub(super) fn programs(pi_home: &Path) -> Result<Vec<String>> {
    let saved = read(pi_home, "auth.json")?;
    let keys = saved.as_object().into_iter().flat_map(|all| all.values());
    Ok(keys
        .filter_map(|saved| saved["key"].as_str())
        .filter(|key| key.starts_with('!'))
        .map(str::to_string)
        .collect())
}

/// The key of the model when pi is set to ask a program for it (`!command`).
/// Such a program reads the keychain or a vault, which a job cannot.
pub(super) async fn model_key(
    home: &Path,
    provider: Option<&str>,
    programs: &[String],
) -> Result<Option<String>> {
    let provider = match provider {
        Some(name) => name.to_string(),
        None => match read(home, "settings.json")?["defaultProvider"].as_str() {
            Some(name) => name.to_string(),
            None => return Ok(None),
        },
    };
    let saved = read(home, "auth.json")?;
    let saved = &saved[&provider];
    let configured = if saved["key"].is_string() {
        if saved["literal"] == true {
            return Ok(None);
        }
        if let Some(key) = saved["key"].as_str().filter(|key| key.starts_with('!')) {
            if !programs.iter().any(|known| known == key) {
                bail!("the program that gives pi its {provider} key is new; if you set it, restart the worker");
            }
        }
        saved["key"].clone()
    } else {
        read(home, "models.json")?["providers"][&provider]["apiKey"].clone()
    };
    let Some(program) = configured.as_str().and_then(|key| key.strip_prefix('!')) else {
        return Ok(None);
    };
    let key = output(Command::new("sh").arg("-c").arg(program))
        .await
        .map(|key| key.trim().to_string())
        // What it printed may name the key.
        .map_err(|_| anyhow::anyhow!("the program that gives pi its {provider} key failed"))?;
    if key.is_empty() || key.contains(char::is_whitespace) {
        bail!("the program that gives pi its {provider} key gave none");
    }
    Ok(Some(key))
}

/// The tokens and keys in an agent's file of its sign-in. Other fields name
/// scopes and plans, which are no secrets.
pub(super) fn tokens(path: &Path) -> Result<Vec<String>> {
    fn collect(value: &Value, secret: bool, into: &mut Vec<String>) {
        match value {
            Value::String(text) if secret && text.len() >= SECRET_MIN_LEN => {
                into.push(text.clone())
            }
            Value::Object(fields) => {
                for (key, item) in fields {
                    let key = key.to_lowercase();
                    let named = key.contains("token") || key.contains("key");
                    collect(item, named, into);
                }
            }
            Value::Array(items) => items.iter().for_each(|item| collect(item, secret, into)),
            _ => {}
        }
    }
    let content = std::fs::read_to_string(path)?;
    let Ok(saved) = serde_json::from_str(&content) else {
        // Then the file is the token.
        let token = content.trim().to_string();
        return Ok(Some(token)
            .filter(|token| token.len() >= SECRET_MIN_LEN)
            .into_iter()
            .collect());
    };
    let mut found = Vec::new();
    collect(&saved, false, &mut found);
    Ok(found)
}

/// The tokens and keys pi signs in with.
pub(super) fn secrets(pi_home: &Path) -> Result<Vec<String>> {
    fn collect(value: &Value, secret: bool, into: &mut Vec<String>) {
        match value {
            Value::String(text)
                if secret
                    && text.len() >= SECRET_MIN_LEN
                    // Endpoints and account names are in the files too.
                    && !text.starts_with("http")
                    && !text.starts_with('!')
                    && !text.contains('@') =>
            {
                into.push(text.clone())
            }
            Value::Array(items) => items.iter().for_each(|item| collect(item, secret, into)),
            Value::Object(fields) => fields
                .iter()
                .for_each(|(key, item)| collect(item, secret || key == "apiKey", into)),
            _ => {}
        }
    }
    let mut secrets = Vec::new();
    for (name, all) in [
        ("auth.json", true),
        ("chatgpt-sessions.json", true),
        ("models.json", false),
    ] {
        collect(&read(pi_home, name)?, all, &mut secrets);
    }
    Ok(secrets)
}
