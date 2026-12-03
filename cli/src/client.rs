use anyhow::{anyhow, Context, Result};
use reqwest::{header, Client};
use serde::de::DeserializeOwned;
use tachyon_sdk::apis::configuration::Configuration;

use crate::auth;
use crate::response_contract::TachyonResponseContract;

/// Non-secret context used to explain authentication failures.
#[derive(Debug, Clone)]
pub struct AuthDiagnostics {
    pub profile: Option<String>,
    pub token_kind: Option<String>,
    pub oauth_client_configured: bool,
}

/// Structured HTTP error returned by [`ApiClient`] requests.
///
/// Carries the HTTP status as a typed value so callers can branch on it
/// (e.g. retry on 404) without parsing the human-readable message. The
/// `Display` output is kept byte-compatible with the previous inline
/// `anyhow!` message so existing user-facing logs are unchanged.
#[derive(Debug)]
pub struct HttpError {
    pub method: String,
    pub path: String,
    pub status: reqwest::StatusCode,
    pub body: String,
    /// Extra authentication diagnostics appended for 401 responses.
    pub diagnostics: Option<String>,
    /// `retry-after` seconds advertised by the server, for 429 responses.
    pub retry_after_secs: Option<u64>,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {} failed: status={}, body={}",
            self.method, self.path, self.status, self.body
        )?;
        if let Some(diagnostics) = &self.diagnostics {
            write!(f, "\n{diagnostics}")?;
        }
        Ok(())
    }
}

impl std::error::Error for HttpError {}

/// Returns the HTTP status of `err` when it originates from an [`ApiClient`]
/// request, without relying on string matching. Returns `None` for errors that
/// are not [`HttpError`] (e.g. transport/parse failures).
pub fn http_error_status(err: &anyhow::Error) -> Option<reqwest::StatusCode> {
    err.downcast_ref::<HttpError>().map(|e| e.status)
}

/// Header carrying the platform scope that validates access to a tenant the
/// caller is not a direct member of (e.g. the system tenant that holds the
/// host Sentry token).
pub const PLATFORM_ID_HEADER: &str = "x-platform-id";

/// Process-wide platform scope registered once from the CLI global option.
///
/// The value is read whenever an [`ApiClient`] or SDK configuration is built,
/// so every command inherits `--platform-id` without threading it through
/// each call site.
static PLATFORM_ID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Register the platform scope for this process. Returns an error when the
/// value cannot be sent as an HTTP header. Later calls are ignored.
pub fn set_platform_id(platform_id: Option<&str>) -> Result<()> {
    let normalized = platform_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(value) = &normalized {
        header::HeaderValue::from_str(value)
            .with_context(|| format!("invalid --platform-id value: {value}"))?;
    }
    let _ = PLATFORM_ID.set(normalized);
    Ok(())
}

/// Platform scope registered via [`set_platform_id`], if any.
pub fn platform_id() -> Option<&'static str> {
    PLATFORM_ID.get().and_then(|value| value.as_deref())
}

/// Default headers shared by [`ApiClient`] and the generated SDK client.
pub fn default_headers(
    tenant_id: &str,
    platform_id: Option<&str>,
    bearer_token: Option<&str>,
) -> Result<header::HeaderMap> {
    let mut headers = header::HeaderMap::new();
    headers.insert("x-operator-id", header::HeaderValue::from_str(tenant_id)?);
    if let Some(platform_id) = platform_id {
        headers.insert(
            PLATFORM_ID_HEADER,
            header::HeaderValue::from_str(platform_id)?,
        );
    }
    if let Some(token) = bearer_token {
        headers.insert(
            header::AUTHORIZATION,
            header::HeaderValue::from_str(&format!("Bearer {token}"))?,
        );
    }
    Ok(headers)
}

/// HTTP client for the generated SDK that carries the registered platform
/// scope. Generated API calls add `x-operator-id` and the bearer token per
/// request, so only `x-platform-id` is installed as a default header.
///
/// The generated SDK is pinned to reqwest 0.12, so this client is built from
/// the `reqwest12` alias rather than the CLI's own reqwest version.
pub fn sdk_http_client() -> reqwest12::Client {
    let mut headers = reqwest12::header::HeaderMap::new();
    if let Some(platform_id) = platform_id() {
        if let Ok(value) = reqwest12::header::HeaderValue::from_str(platform_id) {
            headers.insert(PLATFORM_ID_HEADER, value);
        }
    }
    reqwest12::Client::builder()
        .default_headers(headers)
        .build()
        .expect("reqwest client with default headers should build")
}

/// Body for [`ApiClient::send`], rebuilt per attempt so a 401 retry can
/// replay a request whose body was already consumed.
pub enum RequestBody<'a> {
    /// No request body.
    None,
    /// A JSON body serialized once by the caller.
    Json(&'a serde_json::Value),
    /// A multipart form produced fresh for each attempt.
    Multipart(&'a dyn Fn() -> reqwest::multipart::Form),
}

impl RequestBody<'_> {
    fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Self::None => request,
            Self::Json(value) => request.json(value),
            Self::Multipart(build) => request.multipart(build()),
        }
    }
}

/// Seconds advertised by a `retry-after` response header, when it is the
/// integer form. HTTP-date values are ignored; callers fall back to their own
/// default wait.
fn retry_after_secs(headers: &header::HeaderMap) -> Option<u64> {
    headers
        .get(header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Shared API client that carries Tachyon auth headers.
pub struct ApiClient {
    pub client: Client,
    /// Headers for operations that must not follow redirects or replay.
    single_attempt_headers: header::HeaderMap,
    pub base_url: String,
    auth_diagnostics: Option<AuthDiagnostics>,
    /// The client's token comes from the workload identity credential mode,
    /// so requests carry the mode's current token instead of the fixed one.
    workload_identity: bool,
}

impl ApiClient {
    /// Build from SDK configuration and tenant ID.
    pub fn new(config: &Configuration, tenant_id: &str) -> Result<Self> {
        Self::new_with_auth_diagnostics(config, tenant_id, None)
    }

    /// Build from SDK configuration and tenant ID with auth diagnostics.
    pub fn new_with_auth_diagnostics(
        config: &Configuration,
        tenant_id: &str,
        auth_diagnostics: Option<AuthDiagnostics>,
    ) -> Result<Self> {
        Self::build(config, tenant_id, platform_id(), auth_diagnostics)
    }

    /// Build for an explicit operator and platform scope instead of the
    /// process-wide `--platform-id`.
    pub fn new_scoped(
        config: &Configuration,
        tenant_id: &str,
        platform_id: Option<&str>,
    ) -> Result<Self> {
        Self::build(config, tenant_id, platform_id, None)
    }

    fn build(
        config: &Configuration,
        tenant_id: &str,
        platform_id: Option<&str>,
        auth_diagnostics: Option<AuthDiagnostics>,
    ) -> Result<Self> {
        let headers = default_headers(
            tenant_id,
            platform_id,
            config.bearer_access_token.as_deref(),
        )?;
        let single_attempt_headers = headers.clone();
        let client = Client::builder().default_headers(headers).build()?;
        let base_url = config.base_path.trim_end_matches('/').to_string();
        Ok(Self {
            client,
            single_attempt_headers,
            base_url,
            auth_diagnostics,
            workload_identity: crate::workload_identity::manages(
                config.bearer_access_token.as_deref(),
            ),
        })
    }

    /// GET a JSON endpoint and deserialize the response.
    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let resp = self.get_response(path).await?;
        resp.json()
            .await
            .with_context(|| format!("parse GET {path}"))
    }

    /// GET an enrolled Tachyon REST endpoint through its compile-time response
    /// contract. Family rollout keeps unenrolled endpoints on [`Self::get`]
    /// until their registry entries and producer comparisons are ready.
    pub async fn get_contract<T: TachyonResponseContract>(&self, path: &str) -> Result<T> {
        if path != T::PATH || T::METHOD != "GET" {
            return Err(anyhow!(
                "response contract {} is registered for {} {}, not GET {path}",
                T::ID,
                T::METHOD,
                T::PATH
            ));
        }
        self.get(path).await
    }

    /// GET an endpoint and return the successful response before reading its
    /// body. Callers that need to distinguish response-header, body-transfer,
    /// and decode time can use this method without bypassing the shared 401
    /// refresh and HTTP error handling.
    pub async fn get_response(&self, path: &str) -> Result<reqwest::Response> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.get(&url))
            .await
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(token) = self.refresh_bearer_after_401().await {
                    let retry = self
                        .client
                        .get(&url)
                        .bearer_auth(token)
                        .send()
                        .await
                        .with_context(|| format!("GET {url}"))?;
                    return self.response_or_error("GET", path, retry).await;
                }
            }
            let body = resp.text().await.unwrap_or_default();
            return Err(self.http_error("GET", path, status, &body));
        }
        Ok(resp)
    }

    /// GET with query parameters.
    pub async fn get_query<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.get(&url))
            .await
            .query(query)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(token) = self.refresh_bearer_after_401().await {
                    let retry = self
                        .client
                        .get(&url)
                        .query(query)
                        .bearer_auth(token)
                        .send()
                        .await
                        .with_context(|| format!("GET {url}"))?;
                    return self.json_or_error("GET", path, retry).await;
                }
            }
            let body = resp.text().await.unwrap_or_default();
            return Err(self.http_error("GET", path, status, &body));
        }
        resp.json()
            .await
            .with_context(|| format!("parse GET {path}"))
    }

    /// POST a JSON body and deserialize the response.
    pub async fn post<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.post(&url))
            .await
            .json(body)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(token) = self.refresh_bearer_after_401().await {
                    let retry = self
                        .client
                        .post(&url)
                        .json(body)
                        .bearer_auth(token)
                        .send()
                        .await
                        .with_context(|| format!("POST {url}"))?;
                    return self.json_or_error("POST", path, retry).await;
                }
            }
            let body_text = resp.text().await.unwrap_or_default();
            return Err(self.http_error("POST", path, status, &body_text));
        }
        resp.json()
            .await
            .with_context(|| format!("parse POST {path}"))
    }

    /// POST a JSON body exactly once and deserialize the response.
    ///
    /// Unlike [`Self::post`], this method never replays the request after a
    /// 401. Use it for non-idempotent operations where the server might have
    /// accepted the request before the client observes a failure.
    pub async fn post_once<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.post(&url))
            .await
            .json(body)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        self.json_or_error("POST", path, resp).await
    }

    /// Send one non-redirecting POST and require HTTP 202.
    /// An unknown result must be reconciled rather than resubmitted blindly.
    pub async fn post_accepted_once_no_redirect<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let single_attempt_client = Client::builder()
            .default_headers(self.single_attempt_headers.clone())
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        let resp = self
            .authorize(single_attempt_client.post(&url))
            .await
            .json(body)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        if resp.status() != reqwest::StatusCode::ACCEPTED {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(self.http_error("POST", path, status, &body));
        }
        resp.json()
            .await
            .with_context(|| format!("parse POST {path}"))
    }

    /// POST with no response body expected (returns status text).
    pub async fn post_no_body(&self, path: &str) -> Result<String> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.post(&url))
            .await
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(token) = self.refresh_bearer_after_401().await {
                    let retry = self
                        .client
                        .post(&url)
                        .bearer_auth(token)
                        .send()
                        .await
                        .with_context(|| format!("POST {url}"))?;
                    let retry_status = retry.status();
                    if retry_status.is_success() {
                        return Ok(retry_status.to_string());
                    }
                    let body = retry.text().await.unwrap_or_default();
                    return Err(self.http_error("POST", path, retry_status, &body));
                }
            }
            let body = resp.text().await.unwrap_or_default();
            return Err(self.http_error("POST", path, status, &body));
        }
        Ok(status.to_string())
    }

    /// POST a JSON body where no response body is needed.
    pub async fn post_no_response<B: serde::Serialize>(&self, path: &str, body: &B) -> Result<()> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.post(&url))
            .await
            .json(body)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(token) = self.refresh_bearer_after_401().await {
                    let retry = self
                        .client
                        .post(&url)
                        .json(body)
                        .bearer_auth(token)
                        .send()
                        .await
                        .with_context(|| format!("POST {url}"))?;
                    let retry_status = retry.status();
                    if retry_status.is_success() {
                        return Ok(());
                    }
                    let body_text = retry.text().await.unwrap_or_default();
                    return Err(self.http_error("POST", path, retry_status, &body_text));
                }
            }
            let body_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "POST {path} failed: status={status}, body={body_text}"
            ));
        }
        Ok(())
    }

    /// PATCH a JSON body.
    pub async fn patch<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.patch(&url))
            .await
            .json(body)
            .send()
            .await
            .with_context(|| format!("PATCH {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(token) = self.refresh_bearer_after_401().await {
                    let retry = self
                        .client
                        .patch(&url)
                        .json(body)
                        .bearer_auth(token)
                        .send()
                        .await
                        .with_context(|| format!("PATCH {url}"))?;
                    return self.json_or_error("PATCH", path, retry).await;
                }
            }
            let body_text = resp.text().await.unwrap_or_default();
            return Err(self.http_error("PATCH", path, status, &body_text));
        }
        resp.json()
            .await
            .with_context(|| format!("parse PATCH {path}"))
    }

    /// PUT a JSON body.
    pub async fn put<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.put(&url))
            .await
            .json(body)
            .send()
            .await
            .with_context(|| format!("PUT {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(token) = self.refresh_bearer_after_401().await {
                    let retry = self
                        .client
                        .put(&url)
                        .json(body)
                        .bearer_auth(token)
                        .send()
                        .await
                        .with_context(|| format!("PUT {url}"))?;
                    return self.json_or_error("PUT", path, retry).await;
                }
            }
            let body_text = resp.text().await.unwrap_or_default();
            return Err(self.http_error("PUT", path, status, &body_text));
        }
        resp.json()
            .await
            .with_context(|| format!("parse PUT {path}"))
    }

    /// DELETE an endpoint.
    pub async fn delete(&self, path: &str) -> Result<()> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.delete(&url))
            .await
            .send()
            .await
            .with_context(|| format!("DELETE {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(token) = self.refresh_bearer_after_401().await {
                    let retry = self
                        .client
                        .delete(&url)
                        .bearer_auth(token)
                        .send()
                        .await
                        .with_context(|| format!("DELETE {url}"))?;
                    let retry_status = retry.status();
                    if retry_status.is_success() {
                        return Ok(());
                    }
                    let body = retry.text().await.unwrap_or_default();
                    return Err(self.http_error("DELETE", path, retry_status, &body));
                }
            }
            let body = resp.text().await.unwrap_or_default();
            return Err(self.http_error("DELETE", path, status, &body));
        }
        Ok(())
    }

    /// DELETE a JSON endpoint and deserialize the response.
    pub async fn delete_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .authorize(self.client.delete(&url))
            .await
            .send()
            .await
            .with_context(|| format!("DELETE {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(token) = self.refresh_bearer_after_401().await {
                    let retry = self
                        .client
                        .delete(&url)
                        .bearer_auth(token)
                        .send()
                        .await
                        .with_context(|| format!("DELETE {url}"))?;
                    return self.json_or_error("DELETE", path, retry).await;
                }
            }
            let body = resp.text().await.unwrap_or_default();
            return Err(self.http_error("DELETE", path, status, &body));
        }
        resp.json()
            .await
            .with_context(|| format!("parse DELETE {path}"))
    }

    /// Send a request that needs per-call headers or a non-JSON body, and
    /// return the successful response without reading it.
    ///
    /// The JSON helpers above cover the common case; this one exists for
    /// endpoints that take an extra header (such as `x-data-purpose`) or a
    /// multipart upload. It keeps the shared 401-refresh retry, and records
    /// the `retry-after` seconds on the error so callers can tell the user
    /// how long to wait after a 429.
    ///
    /// `body` is rebuilt for each attempt, so the 401 retry can replay a
    /// multipart upload that was already consumed by the first attempt.
    pub async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        headers: &[(&str, String)],
        body: &RequestBody<'_>,
    ) -> Result<reqwest::Response> {
        let url = format!("{}{}", self.base_url, path);
        let method_label = method.as_str().to_string();
        let attempt = |bearer: Option<String>| {
            let mut request = self.client.request(method.clone(), &url);
            for (name, value) in headers {
                request = request.header(*name, value);
            }
            if let Some(token) = bearer {
                request = request.bearer_auth(token);
            }
            body.apply(request)
        };

        let resp = attempt(self.workload_identity_bearer().await)
            .send()
            .await
            .with_context(|| format!("{method_label} {url}"))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }

        if status == reqwest::StatusCode::UNAUTHORIZED {
            if let Some(token) = self.refresh_bearer_after_401().await {
                let retry = attempt(Some(token))
                    .send()
                    .await
                    .with_context(|| format!("{method_label} {url}"))?;
                let retry_status = retry.status();
                if retry_status.is_success() {
                    return Ok(retry);
                }
                let retry_after = retry_after_secs(retry.headers());
                let body_text = retry.text().await.unwrap_or_default();
                return Err(self.http_error_with_retry_after(
                    &method_label,
                    path,
                    retry_status,
                    &body_text,
                    retry_after,
                ));
            }
        }

        let retry_after = retry_after_secs(resp.headers());
        let body_text = resp.text().await.unwrap_or_default();
        Err(self.http_error_with_retry_after(&method_label, path, status, &body_text, retry_after))
    }

    async fn json_or_error<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        resp: reqwest::Response,
    ) -> Result<T> {
        let resp = self.response_or_error(method, path, resp).await?;
        resp.json()
            .await
            .with_context(|| format!("parse {method} {path}"))
    }

    async fn response_or_error(
        &self,
        method: &str,
        path: &str,
        resp: reqwest::Response,
    ) -> Result<reqwest::Response> {
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(self.http_error(method, path, status, &body));
        }
        Ok(resp)
    }

    /// Bearer token of the workload identity credential mode, which can
    /// change during a long-running command, so it is read per request
    /// instead of being fixed in the client's default headers.
    pub(crate) async fn workload_identity_bearer(&self) -> Option<String> {
        if !self.workload_identity {
            return None;
        }
        crate::workload_identity::current_token()
            .await
            .and_then(|result| result.ok())
    }

    /// Attach the current workload identity token, which overrides the
    /// default `Authorization` header; other modes keep the request as is.
    /// Callers that build requests on [`Self::client`] directly must pass
    /// them through here, or a long-running command keeps the first token.
    pub async fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.workload_identity_bearer().await {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    pub(crate) async fn refresh_bearer_after_401(&self) -> Option<String> {
        if self.workload_identity {
            return crate::workload_identity::refresh_after_401().await;
        }
        if crate::workload_identity::is_active() {
            // An explicitly supplied credential has nothing to refresh.
            return None;
        }
        let context = auth::runtime_auth_context()?;
        let creds = match auth::load_profile(&context.profile) {
            Ok(Some(creds)) => creds,
            Ok(None) => return None,
            Err(err) => {
                eprintln!(
                    "Warning: failed to load profile '{}' for token refresh: {err}",
                    context.profile
                );
                return None;
            }
        };
        if creds
            .refresh_token
            .as_deref()
            .unwrap_or_default()
            .is_empty()
        {
            return None;
        }

        match auth::refresh_access_token(&context.oauth_config, &context.profile, &creds).await {
            Ok(new_creds) => {
                let selected = auth::select_api_bearer_token(&new_creds);
                let token_kind = selected
                    .as_ref()
                    .map(|token| token.kind.as_str())
                    .unwrap_or("none");
                eprintln!(
                    "Token refreshed after 401 (profile: {}, api_token={token_kind}).",
                    context.profile
                );
                selected.map(|token| token.value)
            }
            Err(err) => {
                eprintln!(
                    "Warning: token refresh after 401 failed for profile '{}': {err}.",
                    context.profile
                );
                None
            }
        }
    }

    fn http_error(
        &self,
        method: &str,
        path: &str,
        status: reqwest::StatusCode,
        body: &str,
    ) -> anyhow::Error {
        self.http_error_with_retry_after(method, path, status, body, None)
    }

    fn http_error_with_retry_after(
        &self,
        method: &str,
        path: &str,
        status: reqwest::StatusCode,
        body: &str,
        retry_after_secs: Option<u64>,
    ) -> anyhow::Error {
        let make = |diagnostics: Option<String>| {
            anyhow::Error::new(HttpError {
                method: method.to_string(),
                path: path.to_string(),
                status,
                body: body.to_string(),
                diagnostics,
                retry_after_secs,
            })
        };

        if status != reqwest::StatusCode::UNAUTHORIZED {
            return make(None);
        }

        let Some(diagnostics) = &self.auth_diagnostics else {
            return make(None);
        };

        let profile = diagnostics.profile.as_deref().unwrap_or("-");
        let token_kind = diagnostics.token_kind.as_deref().unwrap_or("-");
        let oauth_client = if diagnostics.oauth_client_configured {
            "configured"
        } else {
            "not configured"
        };

        make(Some(format!(
            "Authentication diagnostics: profile='{profile}', token_kind='{token_kind}', \
             oauth_client={oauth_client}, api_base='{}'. \
             If this is `verify token failed`, check that the profile was created \
             by the intended Cognito OAuth client, the token issuer matches the \
             API Cognito user pool, and the API COGNITO_ALLOWED_CLIENT_IDS includes \
             the CLI OAuth client. For ID tokens inspect `aud`; for access tokens \
             inspect `client_id`. Re-run `tachyon auth login --profile {profile}` \
             after correcting the client/issuer/audience configuration.",
            self.base_url
        )))
    }
}

/// Format helper: truncate a string with ellipsis if longer than max_len.
pub fn truncate(s: &str, max_len: usize) -> String {
    if s.chars().count() > max_len {
        let truncated: String = s.chars().take(max_len.saturating_sub(3)).collect();
        format!("{truncated}...")
    } else {
        s.to_string()
    }
}

/// Format helper: print a JSON value as pretty-printed JSON.
pub fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    fn http_err(status: StatusCode, diagnostics: Option<&str>) -> anyhow::Error {
        anyhow::Error::new(HttpError {
            method: "GET".to_string(),
            path: "/v1/compute/builds/b_123/logs".to_string(),
            status,
            body: status.canonical_reason().unwrap_or("error").to_string(),
            diagnostics: diagnostics.map(str::to_string),
            retry_after_secs: None,
        })
    }

    #[test]
    fn http_error_status_extracts_typed_status() {
        let err = http_err(StatusCode::NOT_FOUND, None);
        assert_eq!(http_error_status(&err), Some(StatusCode::NOT_FOUND));

        let err = http_err(StatusCode::INTERNAL_SERVER_ERROR, None);
        assert_eq!(
            http_error_status(&err),
            Some(StatusCode::INTERNAL_SERVER_ERROR)
        );
    }

    #[test]
    fn http_error_status_is_none_for_non_http_errors() {
        let err = anyhow::anyhow!("transport failure");
        assert_eq!(http_error_status(&err), None);
    }

    #[test]
    fn http_error_display_is_backward_compatible() {
        // The previous string-parsing call site matched this exact substring;
        // keep it stable so logs and any external scrapers are unaffected.
        let err = http_err(StatusCode::NOT_FOUND, None);
        assert!(err.to_string().contains("status=404 Not Found"));
    }

    #[test]
    fn http_error_display_includes_diagnostics_when_present() {
        let err = http_err(
            StatusCode::UNAUTHORIZED,
            Some("Authentication diagnostics: ..."),
        );
        let rendered = err.to_string();
        assert!(rendered.contains("status=401 Unauthorized"));
        assert!(rendered.contains("Authentication diagnostics: ..."));
    }
}

#[cfg(test)]
mod platform_scope_tests {
    use super::*;

    #[test]
    fn default_headers_include_platform_scope_only_when_set() {
        let without = default_headers("tn_operator", None, Some("token")).unwrap();
        assert_eq!(without.get("x-operator-id").unwrap(), "tn_operator");
        assert!(without.get(PLATFORM_ID_HEADER).is_none());
        assert_eq!(without.get(header::AUTHORIZATION).unwrap(), "Bearer token");

        let with = default_headers("tn_operator", Some("tn_platform"), None).unwrap();
        assert_eq!(with.get(PLATFORM_ID_HEADER).unwrap(), "tn_platform");
        assert!(with.get(header::AUTHORIZATION).is_none());
    }

    #[test]
    fn default_headers_reject_platform_scope_that_is_not_a_header_value() {
        assert!(default_headers("tn_operator", Some("bad\nvalue"), None).is_err());
    }
}
