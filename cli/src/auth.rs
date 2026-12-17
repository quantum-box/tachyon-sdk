use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::Rng;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Polling interval when waiting for the callback relay.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Maximum time to wait for the user to complete login.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// Maximum time a single loopback connection may take to send its request line.
const LOOPBACK_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Loopback ports tried in order for `tachyon auth login`. Each one is
/// registered on the CLI Cognito app client as `http://localhost:{port}/callback`,
/// so changing this list requires changing the Cognito client too.
pub const LOOPBACK_PORTS: [u16; 3] = [42813, 42814, 42815];

/// Prefix hashed with the OAuth `state` to derive the terminal confirmation
/// code for `--no-browser` logins. The Tachyon API derives the same code.
const USER_CODE_HASH_PREFIX: &str = "tachyon-cli-login:";

/// Default profile name when none is configured.
pub const DEFAULT_PROFILE: &str = "default";
pub const DEFAULT_OAUTH_SCOPES: &[&str] = &[
    "openid",
    "profile",
    "email",
    "aws.cognito.signin.user.admin",
];

/// Cognito OAuth configuration.
#[derive(Debug, Clone)]
pub struct OAuthConfig {
    pub cognito_domain: String,
    pub client_id: String,
    pub client_secret: String,
    pub scopes: Vec<String>,
}

/// Runtime OAuth context used by HTTP clients to refresh after a 401.
#[derive(Debug, Clone)]
pub struct RuntimeAuthContext {
    pub profile: String,
    pub oauth_config: OAuthConfig,
}

static RUNTIME_AUTH_CONTEXT: OnceLock<RwLock<Option<RuntimeAuthContext>>> = OnceLock::new();

pub fn set_runtime_auth_context(profile: String, oauth_config: OAuthConfig) {
    let lock = RUNTIME_AUTH_CONTEXT.get_or_init(|| RwLock::new(None));
    if let Ok(mut context) = lock.write() {
        *context = Some(RuntimeAuthContext {
            profile,
            oauth_config,
        });
    }
}

pub fn runtime_auth_context() -> Option<RuntimeAuthContext> {
    RUNTIME_AUTH_CONTEXT
        .get()
        .and_then(|context| context.read().ok().and_then(|context| context.clone()))
}

impl OAuthConfig {
    /// `prompt=login` makes Cognito ask for credentials even when the browser
    /// still holds a Hosted UI session, so each profile can log in as a
    /// different account.
    pub fn authorize_url(&self, redirect_uri: &str, state: &str, code_challenge: &str) -> String {
        let scopes = self.scopes.join("+");
        format!(
            "{}/oauth2/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256&prompt=login",
            self.cognito_domain,
            urlencoding::encode(&self.client_id),
            urlencoding::encode(redirect_uri),
            scopes,
            urlencoding::encode(state),
            urlencoding::encode(code_challenge),
        )
    }

    pub fn token_url(&self) -> String {
        format!("{}/oauth2/token", self.cognito_domain)
    }
}

fn oauth_client_form_fields(oauth_config: &OAuthConfig) -> Vec<(&'static str, &str)> {
    let mut fields = vec![("client_id", oauth_config.client_id.as_str())];
    if !oauth_config.client_secret.trim().is_empty() {
        fields.push(("client_secret", oauth_config.client_secret.trim()));
    }
    fields
}

impl Default for OAuthConfig {
    fn default() -> Self {
        Self {
            cognito_domain: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            scopes: DEFAULT_OAUTH_SCOPES
                .iter()
                .map(|scope| (*scope).to_string())
                .collect(),
        }
    }
}

/// Stored credentials on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCredentials {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub expires_at: Option<i64>,
    pub token_type: String,
    /// Default operator (tenant) ID saved after login.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_id: Option<String>,
}

/// Token kind selected for Tachyon API Bearer authentication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiTokenKind {
    Access,
    Id,
    ApiKey,
    WorkloadIdentity,
}

impl ApiTokenKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Access => "access_token",
            Self::Id => "id_token",
            Self::ApiKey => "api_key",
            Self::WorkloadIdentity => "workload_identity",
        }
    }
}

/// Bearer token selected for Tachyon API calls.
#[derive(Debug, Clone)]
pub struct ApiBearerToken {
    pub value: String,
    pub kind: ApiTokenKind,
}

/// Select the token used as `Authorization: Bearer ...` for Tachyon API calls.
///
/// Cognito and Tachyon OAuth access tokens are the API credential. ID tokens
/// are only a fallback for legacy profile files that do not contain an access
/// token.
pub fn select_api_bearer_token(creds: &StoredCredentials) -> Option<ApiBearerToken> {
    if !creds.access_token.trim().is_empty() {
        return Some(ApiBearerToken {
            value: creds.access_token.clone(),
            kind: ApiTokenKind::Access,
        });
    }
    creds
        .id_token
        .as_ref()
        .filter(|token| !token.trim().is_empty())
        .map(|token| ApiBearerToken {
            value: token.clone(),
            kind: ApiTokenKind::Id,
        })
}

/// Cognito token endpoint response.
#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<i64>,
    token_type: String,
}

/// Response from the poll endpoint.
#[derive(Debug, Deserialize)]
struct PollResponse {
    code: String,
}

/// Generate a random string for PKCE code_verifier and state.
fn random_string(len: usize) -> String {
    let mut rng = rand::thread_rng();
    let bytes: Vec<u8> = (0..len).map(|_| rng.gen()).collect();
    URL_SAFE_NO_PAD.encode(&bytes)
}

/// Generate PKCE code_verifier and code_challenge (S256).
fn pkce_pair() -> (String, String) {
    let verifier = random_string(32);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest);
    (verifier, challenge)
}

// -------------------------------------------------------------------------
// Profile-aware storage layer (PLT-724 Phase 1).
// -------------------------------------------------------------------------
//
// Storage layout (under `dirs::config_dir()/tachyon/`):
//
//   credentials.json          legacy single-account file (auto-migrated to
//                             profiles/default.json on first access; kept on
//                             disk so users can downgrade if needed).
//   active_profile            plain text containing the active profile name.
//   profiles/<name>.json      one StoredCredentials JSON per profile.
//
// Profile name resolution priority (handled by callers):
//   1. `--profile <name>` global CLI flag
//   2. `TACHYON_PROFILE` env var (collapsed into the flag by clap)
//   3. `active_profile` file
//   4. `DEFAULT_PROFILE` ("default")
//
// TODO(PLT-724-phase2): keychain / secret-service / credential-at-rest
// encryption. For now profiles/<name>.json is plaintext with 0o600 perms,
// matching the prior credentials.json behaviour.

/// Base config directory, e.g. `~/.config/tachyon/` on Linux.
pub fn config_dir() -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .ok_or_else(|| anyhow!("could not determine config directory"))?
        .join("tachyon"))
}

/// Path to the legacy single-account credentials file.
pub fn credentials_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("credentials.json"))
}

/// Directory containing per-profile credentials files.
pub fn profiles_dir() -> Result<PathBuf> {
    Ok(config_dir()?.join("profiles"))
}

/// Path to the file that records the currently-active profile name.
pub fn active_profile_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("active_profile"))
}

/// Reject names that would escape the profiles dir or contain shell-hostile
/// characters. Allowed: ASCII letters / digits / `_` / `.` / `-`, length 1..=64,
/// not equal to `.` or `..`.
pub fn validate_profile_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(anyhow!("profile name must not be empty"));
    }
    if name.len() > 64 {
        return Err(anyhow!("profile name must be 64 chars or fewer"));
    }
    if name == "." || name == ".." {
        return Err(anyhow!("profile name '{name}' is reserved"));
    }
    for c in name.chars() {
        let ok = c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.';
        if !ok {
            return Err(anyhow!(
                "profile name '{name}' contains invalid character '{c}' \
                 (allowed: a-z, A-Z, 0-9, _, -, .)"
            ));
        }
    }
    Ok(())
}

/// Path to a profile's credentials file. Validates the name first.
pub fn profile_path(name: &str) -> Result<PathBuf> {
    validate_profile_name(name)?;
    Ok(profiles_dir()?.join(format!("{name}.json")))
}

/// Read the active profile name.
///
/// Returns `DEFAULT_PROFILE` if the pointer file is missing, empty, or invalid.
pub fn read_active_profile() -> Result<String> {
    let path = active_profile_path()?;
    if !path.exists() {
        return Ok(DEFAULT_PROFILE.to_string());
    }
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_PROFILE.to_string());
    }
    // Defensive: refuse to honour a corrupt value rather than treat it as a
    // valid profile (which would silently look up a non-existent file).
    validate_profile_name(trimmed).with_context(|| {
        format!(
            "{} contains an invalid profile name; \
             run `tachyon auth use <name>` to fix",
            path.display()
        )
    })?;
    Ok(trimmed.to_string())
}

/// Write the active profile pointer atomically (write tmp + rename).
pub fn write_active_profile(name: &str) -> Result<()> {
    validate_profile_name(name)?;
    let dir = config_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let path = active_profile_path()?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{name}\n"))
        .with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path)
        .with_context(|| format!("failed to rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

/// List profile names currently on disk, sorted.
pub fn list_profiles() -> Result<Vec<String>> {
    let dir = profiles_dir()?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in
        std::fs::read_dir(&dir).with_context(|| format!("failed to read {}", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_profile_name(stem).is_err() {
            continue;
        }
        names.push(stem.to_string());
    }
    names.sort();
    Ok(names)
}

/// Load credentials for a specific profile. Returns `Ok(None)` when the
/// profile file does not exist (i.e. user has not logged in yet).
pub fn load_profile(name: &str) -> Result<Option<StoredCredentials>> {
    let path = profile_path(name)?;
    if !path.exists() {
        return Ok(None);
    }
    let data = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let creds: StoredCredentials = serde_json::from_str(&data)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(Some(creds))
}

/// Save credentials for a specific profile (creates dirs as needed, 0o600).
pub fn save_profile(name: &str, creds: &StoredCredentials) -> Result<()> {
    let path = profile_path(name)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let data = serde_json::to_string_pretty(creds)?;
    std::fs::write(&path, data).with_context(|| format!("failed to write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Save the legacy single-account credentials file for older tooling and
/// scripts that still read `~/.config/tachyon/credentials.json` directly.
pub fn save_legacy_credentials(creds: &StoredCredentials) -> Result<()> {
    let dir = config_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let path = credentials_path()?;
    let tmp = path.with_extension("tmp");
    let data = serde_json::to_string_pretty(creds)?;
    std::fs::write(&tmp, data).with_context(|| format!("failed to write {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, &path)
        .with_context(|| format!("failed to rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

/// Delete a profile's credentials file. Returns `true` if the file existed.
pub fn delete_profile(name: &str) -> Result<bool> {
    let path = profile_path(name)?;
    if !path.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&path).with_context(|| format!("failed to remove {}", path.display()))?;
    Ok(true)
}

/// Copy any legacy `credentials.json` into `profiles/default.json` if the
/// latter does not yet exist. The legacy file is intentionally left in place
/// so users can roll back to an older CLI build if they need to.
///
/// Idempotent: a no-op once `profiles/default.json` exists.
///
/// Tolerant of malformed legacy files: emits a warning and returns Ok so the
/// CLI can still run when a user has a stale/partial credentials.json from
/// an older format.
pub fn migrate_legacy_if_needed() -> Result<()> {
    let legacy = credentials_path()?;
    if !legacy.exists() {
        return Ok(());
    }
    let default_path = profile_path(DEFAULT_PROFILE)?;
    if default_path.exists() {
        return Ok(());
    }
    let data = match std::fs::read_to_string(&legacy) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "Warning: legacy credentials file {} unreadable ({e}); skipping migration.",
                legacy.display()
            );
            return Ok(());
        }
    };
    let creds: StoredCredentials = match serde_json::from_str(&data) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "Warning: legacy credentials file {} could not be parsed ({e}); \
                 skipping migration. Run `tachyon auth login` to create a fresh profile.",
                legacy.display()
            );
            return Ok(());
        }
    };
    if let Err(e) = save_profile(DEFAULT_PROFILE, &creds) {
        eprintln!(
            "Warning: failed to write migrated profile {}: {e}",
            default_path.display()
        );
        return Ok(());
    }
    eprintln!(
        "Migrated legacy credentials to profile '{}': {}",
        DEFAULT_PROFILE,
        default_path.display()
    );
    Ok(())
}

/// Resolve the active profile name given an optional CLI/env override.
///
/// Priority: explicit override (CLI flag or `TACHYON_PROFILE` env, both
/// collapsed into one `Option<String>` by clap) > `active_profile` file >
/// `DEFAULT_PROFILE`.
///
/// Always runs `migrate_legacy_if_needed` first so legacy single-account
/// installs see their data under the `default` profile transparently.
pub fn resolve_active_profile(explicit: Option<&str>) -> Result<String> {
    migrate_legacy_if_needed()?;
    if let Some(name) = explicit {
        validate_profile_name(name)?;
        return Ok(name.to_string());
    }
    read_active_profile()
}

// -------------------------------------------------------------------------
// OAuth flow (per-profile).
// -------------------------------------------------------------------------

/// Exchange authorization code for tokens at the Cognito token endpoint.
async fn exchange_code(
    oauth_config: &OAuthConfig,
    redirect_uri: &str,
    code: &str,
    code_verifier: &str,
) -> Result<TokenResponse> {
    let mut form = oauth_client_form_fields(oauth_config);
    form.extend([
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("code_verifier", code_verifier),
    ]);
    let client = Client::new();
    let resp = client
        .post(oauth_config.token_url())
        .form(&form)
        .send()
        .await
        .context("failed to request token")?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!(
            "token exchange failed: status={status}, body={body}"
        ));
    }

    resp.json::<TokenResponse>()
        .await
        .context("failed to parse token response")
}

/// Poll the callback relay endpoint until the authorization code is available.
async fn poll_for_code(api_url: &str, state: &str) -> Result<String> {
    let client = Client::new();
    let poll_url = format!(
        "{}/v1/auth/cli/poll?state={}",
        api_url.trim_end_matches('/'),
        state
    );
    let deadline = tokio::time::Instant::now() + LOGIN_TIMEOUT;

    loop {
        if tokio::time::Instant::now() > deadline {
            return Err(anyhow!("login timed out — no response within 5 minutes"));
        }

        tokio::time::sleep(POLL_INTERVAL).await;

        let resp = match client.get(&poll_url).send().await {
            Ok(r) => r,
            Err(_) => continue, // Network error, retry
        };

        if resp.status() == reqwest::StatusCode::OK {
            let poll_resp: PollResponse =
                resp.json().await.context("failed to parse poll response")?;
            return Ok(poll_resp.code);
        }
        // 204 No Content (the code has not been confirmed in the browser yet)
        // or any other status: keep polling until the deadline.
    }
}

/// Terminal confirmation code for a `--no-browser` login.
///
/// The first 5 bytes of `SHA-256("tachyon-cli-login:" + state)`, encoded as
/// RFC 4648 base32 (upper case, no padding) into 8 characters and split as
/// `XXXX-XXXX`. The Tachyon API derives the same code from the same state and
/// only releases the authorization code to `poll` after the user types it in
/// the browser, so the code ties the browser session to this terminal.
pub fn cli_login_user_code(state: &str) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let digest = Sha256::digest(format!("{USER_CODE_HASH_PREFIX}{state}").as_bytes());
    let bits = digest[..5]
        .iter()
        .fold(0_u64, |acc, byte| (acc << 8) | u64::from(*byte));
    let chars: String = (0..8)
        .map(|i| {
            let index = (bits >> (35 - i * 5)) & 0x1f;
            char::from(ALPHABET[index as usize])
        })
        .collect();
    format!("{}-{}", &chars[..4], &chars[4..])
}

/// `redirect_uri` for a loopback login on `port`. The host is `localhost`
/// because that is the exact value registered on the Cognito app client.
fn loopback_redirect_uri(port: u16) -> String {
    format!("http://localhost:{port}/callback")
}

/// Listen on the first free `127.0.0.1` port from `ports`.
async fn bind_loopback(ports: &[u16]) -> Result<(TcpListener, u16)> {
    for &port in ports {
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            return Ok((listener, port));
        }
    }
    let ports = ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    Err(anyhow!(
        "could not listen on 127.0.0.1 port {ports} for the login callback. \
         Stop the program using them, or run `tachyon auth login --no-browser`."
    ))
}

/// Decode an `application/x-www-form-urlencoded` query string.
fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let decode = |raw: &str| {
                let raw = raw.replace('+', " ");
                urlencoding::decode(&raw)
                    .map(|value| value.into_owned())
                    .unwrap_or(raw)
            };
            (decode(key), decode(value))
        })
        .collect()
}

/// Decide what a `GET /callback?...` query means for the login.
fn loopback_callback_code(query: &str, expected_state: &str) -> Result<String> {
    let params = parse_query(query);
    let param = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    if let Some(error) = param("error") {
        let description = param("error_description").unwrap_or_default();
        return Err(anyhow!("login was not authorized: {error} {description}"));
    }
    if param("state") != Some(expected_state) {
        return Err(anyhow!(
            "login callback rejected: its state does not match this login. \
             Run `tachyon auth login` again."
        ));
    }
    match param("code") {
        Some(code) if !code.is_empty() => Ok(code.to_string()),
        _ => Err(anyhow!(
            "login callback did not include an authorization code"
        )),
    }
}

/// Read the request line of one HTTP request and return its method and target.
async fn read_request_line(stream: &mut TcpStream) -> Result<(String, String)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    let read = async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
                break;
            }
        }
        Ok::<_, std::io::Error>(())
    };
    tokio::time::timeout(LOOPBACK_READ_TIMEOUT, read)
        .await
        .context("timed out reading the login callback request")??;
    let head = String::from_utf8_lossy(&buf);
    let mut parts = head.lines().next().unwrap_or_default().split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(method), Some(target)) => Ok((method.to_string(), target.to_string())),
        _ => Err(anyhow!("malformed login callback request")),
    }
}

async fn write_html(stream: &mut TcpStream, status: &str, title: &str, message: &str) {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family:sans-serif;max-width:32rem;margin:4rem auto\">\
         <h1>{title}</h1><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\n\
         content-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Wait on `listener` for the browser redirect to `/callback` and return the
/// authorization code. Requests to other paths get a 404 and are ignored. The
/// first `/callback` request decides the outcome: a `state` mismatch, an
/// `error=` query, or a missing code ends the login with an error.
async fn receive_loopback_code(listener: &TcpListener, expected_state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .context("failed to accept the login callback connection")?;
        let Ok((method, target)) = read_request_line(&mut stream).await else {
            continue;
        };
        let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
        if method != "GET" || path != "/callback" {
            write_html(&mut stream, "404 Not Found", "Not found", "").await;
            continue;
        }
        return match loopback_callback_code(query, expected_state) {
            Ok(code) => {
                write_html(
                    &mut stream,
                    "200 OK",
                    "Tachyon CLI login complete",
                    "You can close this tab and return to the terminal.",
                )
                .await;
                Ok(code)
            }
            Err(error) => {
                write_html(
                    &mut stream,
                    "400 Bad Request",
                    "Tachyon CLI login failed",
                    "Return to the terminal for details and run the login again.",
                )
                .await;
                Err(error)
            }
        };
    }
}

/// Refresh the access token using a stored refresh token, persisting the
/// result back to the named profile.
pub async fn refresh_access_token(
    oauth_config: &OAuthConfig,
    profile: &str,
    creds: &StoredCredentials,
) -> Result<StoredCredentials> {
    let refresh_token = creds
        .refresh_token
        .as_deref()
        .ok_or_else(|| anyhow!("no refresh token available"))?;

    let mut form = oauth_client_form_fields(oauth_config);
    form.extend([
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ]);
    let client = Client::new();
    let resp = client
        .post(oauth_config.token_url())
        .form(&form)
        .send()
        .await
        .context("failed to request token refresh")?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!(
            "token refresh failed: status={status}, body={body}"
        ));
    }

    let token_resp: TokenResponse = resp
        .json()
        .await
        .context("failed to parse token refresh response")?;

    let now = chrono::Utc::now().timestamp();
    let expires_at = token_resp.expires_in.map(|e| now + e);

    let new_creds = StoredCredentials {
        access_token: token_resp.access_token,
        // Cognito may not return a new refresh token on refresh; keep the old one.
        refresh_token: token_resp
            .refresh_token
            .or_else(|| creds.refresh_token.clone()),
        id_token: token_resp.id_token.or_else(|| creds.id_token.clone()),
        expires_at,
        token_type: token_resp.token_type,
        operator_id: creds.operator_id.clone(),
    };

    save_profile(profile, &new_creds)?;
    save_legacy_credentials(&new_creds)?;
    Ok(new_creds)
}

/// Try to open `url` in the default browser. Returns `false` when disabled via
/// `TACHYON_NO_BROWSER` or when no opener could be launched.
fn open_browser(url: &str) -> bool {
    if std::env::var_os("TACHYON_NO_BROWSER").is_some_and(|v| !v.is_empty() && v != "0") {
        return false;
    }

    let mut cmd = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(target_os = "windows") {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        std::process::Command::new("xdg-open")
    };

    cmd.arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// How `tachyon auth login` receives the authorization code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMethod {
    /// Listen on `127.0.0.1` and let the browser redirect to
    /// `http://localhost:{port}/callback` (RFC 8252). The default.
    Loopback,
    /// Redirect to the Tachyon API and poll it for the code, which it releases
    /// only after the user confirms the terminal code in the same browser.
    /// For `--no-browser`, when the browser runs on another machine.
    Relay,
}

fn print_authorize_url(auth_url: &str, try_browser: bool) {
    if try_browser && open_browser(auth_url) {
        println!("Opened your browser to log in. If it did not open, visit:");
    } else {
        println!("Open the following URL in your browser to log in:");
    }
    println!();
    println!("  {auth_url}");
    println!();
}

/// Run the full OAuth login flow and persist tokens to the named profile.
///
/// Also writes `active_profile` to `profile` if no active profile is set, so
/// a fresh user logging in for the first time has a working setup.
pub async fn login(
    oauth_config: &OAuthConfig,
    api_url: &str,
    profile: &str,
    method: LoginMethod,
) -> Result<()> {
    validate_profile_name(profile)?;

    let state = random_string(16);
    let (code_verifier, code_challenge) = pkce_pair();

    println!();
    println!("Logging in profile '{profile}'.");

    let (code, redirect_uri) = match method {
        LoginMethod::Loopback => {
            let (listener, port) = bind_loopback(&LOOPBACK_PORTS).await?;
            let redirect_uri = loopback_redirect_uri(port);
            let auth_url = oauth_config.authorize_url(&redirect_uri, &state, &code_challenge);
            print_authorize_url(&auth_url, true);
            println!("Waiting for the browser to return to {redirect_uri} ...");
            let code =
                tokio::time::timeout(LOGIN_TIMEOUT, receive_loopback_code(&listener, &state))
                    .await
                    .map_err(|_| anyhow!("login timed out — no response within 5 minutes"))??;
            (code, redirect_uri)
        }
        LoginMethod::Relay => {
            let redirect_uri = format!("{}/v1/auth/cli/callback", api_url.trim_end_matches('/'));
            let auth_url = oauth_config.authorize_url(&redirect_uri, &state, &code_challenge);
            print_authorize_url(&auth_url, false);
            println!(
                "After you sign in, enter this code in your browser: {}",
                cli_login_user_code(&state)
            );
            println!("Only enter it on a page you opened from the URL above.");
            println!();
            println!("Waiting for login to complete...");
            let code = poll_for_code(api_url, &state).await?;
            (code, redirect_uri)
        }
    };

    println!("Exchanging authorization code for tokens...");

    let token_resp = exchange_code(oauth_config, &redirect_uri, &code, &code_verifier).await?;

    let now = chrono::Utc::now().timestamp();
    let expires_at = token_resp.expires_in.map(|e| now + e);

    let mut creds = StoredCredentials {
        access_token: token_resp.access_token,
        refresh_token: token_resp.refresh_token,
        id_token: token_resp.id_token,
        expires_at,
        token_type: token_resp.token_type,
        operator_id: None,
    };

    // Fetch operators and save the default one. If this fails, keep the login
    // result but make the auth/API mismatch visible immediately.
    match fetch_default_operator(api_url, &creds.access_token).await {
        Ok(operator_id) => {
            creds.operator_id = Some(operator_id);
        }
        Err(e) => {
            eprintln!("Warning: login completed but Tachyon API token verification failed: {e}");
            eprintln!(
                "Check the selected profile, OAuth client ID, Cognito issuer, \
                 token audience/client_id, and API COGNITO_ALLOWED_CLIENT_IDS."
            );
        }
    }

    save_profile(profile, &creds)?;
    save_legacy_credentials(&creds)?;

    // First-time setup: if no active_profile pointer exists yet, point at the
    // freshly-logged-in profile so subsequent commands work without an extra
    // `auth use` step.
    if !active_profile_path()?.exists() {
        write_active_profile(profile)?;
    }

    let path = profile_path(profile)?;
    println!(
        "Login successful! Profile '{profile}' saved to {}",
        path.display()
    );
    if let Some(ref op_id) = creds.operator_id {
        println!("Default tenant: {op_id}");
    }

    Ok(())
}

/// Fetch the default operator ID for the logged-in user.
/// Automatically selects if only one exists.
async fn fetch_default_operator(api_url: &str, access_token: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct OperatorEntry {
        id: String,
        #[serde(default)]
        alias: Option<String>,
    }

    let client = Client::new();
    let url = format!(
        "{}/v1/auth/operators/by-user",
        api_url.trim_end_matches('/')
    );
    let resp = client
        .get(&url)
        .bearer_auth(access_token)
        .send()
        .await
        .context("failed to fetch operators")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!(
            "operators fetch failed: status={status}, body={body}"
        ));
    }

    let operators: Vec<OperatorEntry> = resp.json().await.context("failed to parse operators")?;

    match operators.len() {
        0 => Err(anyhow!("no operators found for this user")),
        1 => {
            let op = &operators[0];
            let label = op.alias.as_deref().unwrap_or(&op.id);
            println!("Tenant: {label} ({})", op.id);
            Ok(op.id.clone())
        }
        _ => {
            // Multiple operators — pick the first and show a hint.
            let op = &operators[0];
            let label = op.alias.as_deref().unwrap_or(&op.id);
            println!("Multiple tenants found. Using: {label} ({})", op.id);
            println!("Use --tenant-id or TACHYON_TENANT_ID to override.");
            Ok(op.id.clone())
        }
    }
}

/// Remove a single profile's stored credentials.
///
/// If the removed profile was the active one and other profiles remain, the
/// active pointer is rewritten to the alphabetically-first surviving profile
/// to avoid leaving the CLI in a broken state. If no profiles remain, the
/// pointer is deleted.
pub fn logout(profile: &str) -> Result<()> {
    validate_profile_name(profile)?;
    let removed = delete_profile(profile)?;
    if !removed {
        println!("No stored credentials found for profile '{profile}'.");
        return Ok(());
    }
    println!("Logged out profile '{profile}'.");

    // Repair the active_profile pointer if we just removed the active one.
    let active = read_active_profile().unwrap_or_else(|_| DEFAULT_PROFILE.to_string());
    if active == profile {
        let remaining = list_profiles()?;
        if let Some(next) = remaining.first() {
            write_active_profile(next)?;
            println!("Active profile is now '{next}'.");
        } else {
            // No profiles left — drop the pointer so a fresh login starts clean.
            let path = active_profile_path()?;
            if path.exists() {
                std::fs::remove_file(&path)
                    .with_context(|| format!("failed to remove {}", path.display()))?;
            }
        }
    }
    Ok(())
}

/// Switch the active profile to `name`. Errors if the profile does not exist.
pub fn use_profile(name: &str) -> Result<()> {
    validate_profile_name(name)?;
    migrate_legacy_if_needed()?;
    let path = profile_path(name)?;
    if !path.exists() {
        return Err(anyhow!(
            "profile '{name}' does not exist. \
             Run `tachyon auth login --profile {name}` first, \
             or `tachyon auth list` to see available profiles."
        ));
    }
    write_active_profile(name)?;
    println!("Switched active profile to '{name}'.");
    Ok(())
}

/// Print the list of registered profiles, marking the active one with `*`.
pub fn list_profiles_command() -> Result<()> {
    migrate_legacy_if_needed()?;
    let profiles = list_profiles()?;
    if profiles.is_empty() {
        println!("No profiles registered. Run `tachyon auth login --profile <name>` to start.");
        return Ok(());
    }
    let active = read_active_profile().unwrap_or_else(|_| DEFAULT_PROFILE.to_string());
    println!("  {:<24} TENANT", "PROFILE");
    for name in &profiles {
        let marker = if name == &active { "*" } else { " " };
        let tenant = load_profile(name)
            .ok()
            .flatten()
            .and_then(|c| c.operator_id)
            .unwrap_or_else(|| "-".to_string());
        println!("{marker} {name:<24} {tenant}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pkce_pair_produces_valid_output() {
        let (verifier, challenge) = pkce_pair();
        assert!(!verifier.is_empty());
        assert!(!challenge.is_empty());
        // Verify challenge is SHA-256 of verifier
        let digest = Sha256::digest(verifier.as_bytes());
        let expected = URL_SAFE_NO_PAD.encode(digest);
        assert_eq!(challenge, expected);
    }

    #[test]
    fn test_authorize_url_format() {
        let config = OAuthConfig {
            cognito_domain: "https://auth.example.com".to_string(),
            client_id: "test-client".to_string(),
            client_secret: "test-secret".to_string(),
            scopes: vec!["openid".into(), "profile".into()],
        };
        let url = config.authorize_url("http://localhost:42813/callback", "STATE", "CHALLENGE");
        assert!(url.starts_with("https://auth.example.com/oauth2/authorize?"));
        assert!(url.contains("client_id=test-client"));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A42813%2Fcallback"));
        assert!(url.contains("state=STATE"));
        assert!(url.contains("code_challenge=CHALLENGE"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("scope=openid+profile"));
        assert!(url.contains("prompt=login"));
    }

    #[test]
    fn oauth_client_form_fields_support_public_and_confidential_clients() {
        let mut config = OAuthConfig {
            client_id: "public-client".to_string(),
            ..OAuthConfig::default()
        };

        assert_eq!(
            oauth_client_form_fields(&config),
            vec![("client_id", "public-client")]
        );

        config.client_secret = "explicit-secret".to_string();

        assert_eq!(
            oauth_client_form_fields(&config),
            vec![
                ("client_id", "public-client"),
                ("client_secret", "explicit-secret"),
            ]
        );
    }

    #[test]
    fn api_bearer_prefers_access_token_over_id_token() {
        let creds = StoredCredentials {
            access_token: "access-token".to_string(),
            refresh_token: Some("refresh-token".to_string()),
            id_token: Some("id-token".to_string()),
            expires_at: None,
            token_type: "Bearer".to_string(),
            operator_id: None,
        };

        let selected = select_api_bearer_token(&creds).expect("token selected");

        assert_eq!(selected.kind, ApiTokenKind::Access);
        assert_eq!(selected.value, "access-token");
    }

    #[test]
    fn api_bearer_falls_back_to_id_token_for_legacy_profiles() {
        let creds = StoredCredentials {
            access_token: String::new(),
            refresh_token: None,
            id_token: Some("id-token".to_string()),
            expires_at: None,
            token_type: "Bearer".to_string(),
            operator_id: None,
        };

        let selected = select_api_bearer_token(&creds).expect("token selected");

        assert_eq!(selected.kind, ApiTokenKind::Id);
        assert_eq!(selected.value, "id-token");
    }

    #[test]
    fn validate_profile_name_accepts_typical_names() {
        for name in ["default", "work", "personal", "ACME-Corp", "user_1", "v1.2"] {
            validate_profile_name(name).unwrap_or_else(|e| panic!("{name} rejected: {e}"));
        }
    }

    #[test]
    fn validate_profile_name_rejects_dangerous_inputs() {
        for bad in ["", ".", "..", "a/b", "a\\b", "a b", "a\0b", "name\n"] {
            assert!(
                validate_profile_name(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
        // 65 chars
        let too_long = "a".repeat(65);
        assert!(validate_profile_name(&too_long).is_err());
    }

    #[test]
    fn profile_path_uses_validated_name() {
        // We can't easily check the prefix without env mangling, but we can at
        // least confirm validation runs.
        assert!(profile_path("..").is_err());
        assert!(profile_path("a/b").is_err());
    }

    /// The Tachyon API derives the same code from the same state, so these
    /// values are fixed on purpose: changing them breaks `--no-browser` login.
    #[test]
    fn cli_login_user_code_matches_the_server_derivation() {
        assert_eq!(cli_login_user_code("abc"), "NLH5-C6F2");
        assert_eq!(cli_login_user_code("test-state"), "434E-2PBV");
        assert_eq!(cli_login_user_code("q3Vb0Xc8mJYv5bU0N2e1sA"), "DIV5-AEHW");
    }

    #[test]
    fn cli_login_user_code_is_two_groups_of_base32() {
        let code = cli_login_user_code(&random_string(16));
        assert_eq!(code.len(), 9);
        assert_eq!(&code[4..5], "-");
        assert!(code
            .chars()
            .filter(|c| *c != '-')
            .all(|c| matches!(c, 'A'..='Z' | '2'..='7')));
    }

    #[test]
    fn loopback_redirect_uri_uses_the_registered_localhost_form() {
        assert_eq!(
            loopback_redirect_uri(42813),
            "http://localhost:42813/callback"
        );
        assert_eq!(LOOPBACK_PORTS, [42813, 42814, 42815]);
    }

    #[tokio::test]
    async fn bind_loopback_skips_a_port_in_use() {
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let busy_port = busy.local_addr().unwrap().port();
        let free_port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };

        let (_listener, port) = bind_loopback(&[busy_port, free_port]).await.unwrap();

        assert_eq!(port, free_port);
        assert!(bind_loopback(&[busy_port]).await.is_err());
    }

    async fn send_callback(port: u16, target: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        stream
            .write_all(
                format!("GET {target} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    }

    async fn loopback_listener() -> (TcpListener, u16) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    #[tokio::test]
    async fn loopback_returns_the_code_when_state_matches() {
        let (listener, port) = loopback_listener().await;
        let receiver =
            tokio::spawn(async move { receive_loopback_code(&listener, "state-1").await });

        let not_found = send_callback(port, "/favicon.ico").await;
        let response = send_callback(port, "/callback?code=auth%2Dcode&state=state-1").await;

        assert!(not_found.starts_with("HTTP/1.1 404"));
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("login complete"));
        assert_eq!(receiver.await.unwrap().unwrap(), "auth-code");
    }

    #[tokio::test]
    async fn loopback_rejects_a_callback_with_another_state() {
        let (listener, port) = loopback_listener().await;
        let receiver =
            tokio::spawn(async move { receive_loopback_code(&listener, "state-1").await });

        let response = send_callback(port, "/callback?code=attacker-code&state=state-2").await;

        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        let error = receiver.await.unwrap().unwrap_err().to_string();
        assert!(error.contains("state does not match"), "{error}");
    }

    #[tokio::test]
    async fn loopback_rejects_a_callback_without_state() {
        let (listener, port) = loopback_listener().await;
        let receiver =
            tokio::spawn(async move { receive_loopback_code(&listener, "state-1").await });

        send_callback(port, "/callback?code=attacker-code").await;

        assert!(receiver.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn loopback_ends_the_login_on_an_error_query() {
        let (listener, port) = loopback_listener().await;
        let receiver =
            tokio::spawn(async move { receive_loopback_code(&listener, "state-1").await });

        send_callback(port, "/callback?error=access_denied&state=state-1").await;

        let error = receiver.await.unwrap().unwrap_err().to_string();
        assert!(error.contains("access_denied"), "{error}");
    }
}
