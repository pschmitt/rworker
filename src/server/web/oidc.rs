//! OpenID Connect sign-in for the console: the authorization code flow with
//! PKCE (S256), `state` and `nonce`, against a provider found by discovery.
//!
//! The controller is a confidential client. After the provider's callback it
//! sets a signed, expiring session cookie, which `authorized()` accepts next
//! to the trusted proxy header and the bearer token. Nothing is kept on the
//! server per login: the half-finished login travels in a signed cookie of
//! its own, so a restart only invalidates logins in flight.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::RawQuery;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use openidconnect::core::{
    CoreAuthDisplay, CoreClaimName, CoreClaimType, CoreClient, CoreClientAuthMethod, CoreGrantType,
    CoreIdToken, CoreJsonWebKey, CoreJweContentEncryptionAlgorithm, CoreJweKeyManagementAlgorithm,
    CoreResponseMode, CoreResponseType, CoreSubjectIdentifierType,
};
use openidconnect::url::{Url, form_urlencoded};
use openidconnect::{
    AdditionalProviderMetadata, AuthenticationFlow, AuthorizationCode, ClientId, ClientSecret,
    CsrfToken, EndpointMaybeSet, EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, IssuerUrl,
    Nonce, PkceCodeChallenge, PkceCodeVerifier, ProviderMetadata, RedirectUrl, Scope,
};
use ring::digest;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use super::Failure;

pub(super) const LOGIN_PATH: &str = "/auth/login";
pub(super) const CALLBACK_PATH: &str = "/auth/callback";
pub(super) const LOGOUT_PATH: &str = "/auth/logout";
pub(super) const SIGNED_OUT_PATH: &str = "/auth/signed-out";

const SESSION_COOKIE: &str = "__Host-rworker_session";
const FLOW_COOKIE: &str = "__Host-rworker_login";
/// How long a login may take between the redirect and the callback.
const FLOW_SECONDS: u64 = 600;
const DEFAULT_SESSION_SECONDS: u64 = 12 * 3600;
/// Discovery and the signing keys are fetched again after this.
const PROVIDER_FRESH: Duration = Duration::from_secs(600);
/// A token signed by an unknown key refreshes the keys, at most this often.
const PROVIDER_RETRY: Duration = Duration::from_secs(30);
const DEFAULT_SCOPES: &str = "openid profile groups_name";
const SESSION_PURPOSE: &str = "session";
const FLOW_PURPOSE: &str = "login";

/// The provider's discovery document, with the one extension we use.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct EndSession {
    #[serde(default)]
    end_session_endpoint: Option<String>,
}
impl AdditionalProviderMetadata for EndSession {}

type Metadata = ProviderMetadata<
    EndSession,
    CoreAuthDisplay,
    CoreClientAuthMethod,
    CoreClaimName,
    CoreClaimType,
    CoreGrantType,
    CoreJweContentEncryptionAlgorithm,
    CoreJweKeyManagementAlgorithm,
    CoreJsonWebKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;

type Client = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

#[derive(Debug)]
pub(super) struct HttpError(String);

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HttpError {}

pub(super) type Http = fn(HttpRequest) -> Result<HttpResponse, HttpError>;

/// Where a sign-in went wrong, for the page the browser lands on.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum LoginError {
    /// The login is not the one this browser started, or has expired.
    Invalid,
    /// The provider authenticated the user, but the console is not for them.
    Denied,
    /// The provider could not be reached or answered with something invalid.
    Unavailable,
}

impl LoginError {
    fn status(&self) -> StatusCode {
        match self {
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::Denied => StatusCode::FORBIDDEN,
            Self::Unavailable => StatusCode::BAD_GATEWAY,
        }
    }

    fn message(&self) -> &'static str {
        match self {
            Self::Invalid => "The sign-in expired or did not start in this browser.",
            Self::Denied => "This account cannot access the console.",
            Self::Unavailable => "The identity provider could not complete the sign-in.",
        }
    }
}

pub(super) struct Config {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    /// The console's public origin; the redirect URI is derived from it.
    pub origin: String,
    pub scopes: Vec<String>,
    pub users: Vec<String>,
    pub groups: Vec<String>,
    pub session_seconds: u64,
    pub key: Vec<u8>,
}

struct Provider {
    metadata: Metadata,
    end_session: Option<String>,
    fetched: Instant,
}

pub(super) struct Oidc {
    config: Config,
    key: hmac::Key,
    policy: String,
    http: Http,
    provider: Mutex<Option<Arc<Provider>>>,
}

/// Who signed in.
struct Identity {
    user: String,
    groups: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct SessionClaims {
    /// The user's name.
    u: String,
    /// Expiry, seconds since the epoch.
    e: u64,
    /// Fingerprint of who may sign in: a changed policy ends old sessions.
    p: String,
}

#[derive(Serialize, Deserialize)]
struct FlowClaims {
    s: String,
    n: String,
    v: String,
    r: String,
    e: u64,
}

pub(super) struct Login {
    pub cookie: String,
    pub user: String,
    pub return_to: String,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A name from the provider matches a configured one when they are equal, or
/// when one has a domain (`name@id.example.com`) and the other only the name.
/// The provider is one trusted issuer, so its short names are unambiguous.
fn same_name(entry: &str, claim: &str) -> bool {
    if entry.is_empty() || claim.is_empty() {
        return false;
    }
    let local = |value: &str| value.split('@').next().unwrap_or_default().to_owned();
    entry == claim
        || (!entry.contains('@') && local(claim) == entry)
        || (!claim.contains('@') && local(entry) == claim)
}

/// A same-origin path to return to after the login: anything else becomes `/`.
pub(super) fn safe_return(value: Option<&str>) -> String {
    let Some(value) = value else {
        return "/".to_owned();
    };
    let acceptable = value.len() <= 1024
        && value.starts_with('/')
        && !value.starts_with("//")
        && !value.starts_with("/auth/")
        && value != "/auth"
        && value
            .chars()
            .all(|c| !c.is_control() && !c.is_whitespace() && c != '\\');
    if acceptable {
        value.to_owned()
    } else {
        "/".to_owned()
    }
}

fn cookie_header(name: &str, value: &str, max_age: u64) -> String {
    format!("{name}={value}; Path=/; Max-Age={max_age}; Secure; HttpOnly; SameSite=Lax")
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn random_bytes(count: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; count];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no random numbers".to_owned())?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn env_list(name: &str) -> Vec<String> {
    env_value(name)
        .unwrap_or_default()
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn read_secret(path: &str, what: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("reading {what}: {error}"))?;
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("{what} is empty"));
    }
    Ok(text.to_owned())
}

/// The key that signs the cookies: the configured file, else one generated
/// on first use and kept in the service's state directory.
fn session_key(file: Option<&str>, state_directory: Option<&str>) -> Result<Vec<u8>, String> {
    if let Some(file) = file {
        let key = read_secret(file, "the session key file")?;
        if key.len() < 32 {
            return Err("the session key must have at least 32 characters".to_owned());
        }
        return Ok(key.into_bytes());
    }
    let directory = state_directory
        .and_then(|directories| directories.split(':').next())
        .filter(|directory| !directory.is_empty())
        .ok_or("no session key file and no state directory (STATE_DIRECTORY) to keep one in")?;
    let path: PathBuf = Path::new(directory).join("web-session.key");
    let read = |path: &Path| -> Result<Vec<u8>, String> {
        let key = std::fs::read_to_string(path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        let key = key.trim();
        if key.len() < 32 {
            return Err(format!("{} is too short", path.display()));
        }
        Ok(key.as_bytes().to_vec())
    };
    if path.exists() {
        return read(&path);
    }
    use std::os::unix::fs::OpenOptionsExt;
    let generated = hex(&random_bytes(32)?);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(mut file) => {
            file.write_all(generated.as_bytes())
                .map_err(|error| format!("writing {}: {error}", path.display()))?;
            Ok(generated.into_bytes())
        }
        // Another process created it first.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => read(&path),
        Err(error) => Err(format!("creating {}: {error}", path.display())),
    }
}

impl Config {
    /// `None` unless `RWORKER_WEB_OIDC_ISSUER_URL` is set.
    fn from_env() -> Result<Option<Self>, String> {
        let Some(issuer) = env_value("RWORKER_WEB_OIDC_ISSUER_URL") else {
            return Ok(None);
        };
        let client_id = match env_value("RWORKER_WEB_OIDC_CLIENT_ID") {
            Some(id) => id,
            None => read_secret(
                &env_value("RWORKER_WEB_OIDC_CLIENT_ID_FILE").ok_or(
                    "RWORKER_WEB_OIDC_CLIENT_ID or RWORKER_WEB_OIDC_CLIENT_ID_FILE is not set",
                )?,
                "the client ID file",
            )?,
        };
        let client_secret = read_secret(
            &env_value("RWORKER_WEB_OIDC_CLIENT_SECRET_FILE")
                .ok_or("RWORKER_WEB_OIDC_CLIENT_SECRET_FILE is not set")?,
            "the client secret file",
        )?;
        let origin = env_value("RWORKER_WEB_ORIGIN").ok_or("RWORKER_WEB_ORIGIN is not set")?;
        let scopes = env_value("RWORKER_WEB_OIDC_SCOPES")
            .unwrap_or_else(|| DEFAULT_SCOPES.to_owned())
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let session_seconds = match env_value("RWORKER_WEB_OIDC_SESSION_SECONDS") {
            Some(seconds) => seconds
                .parse::<u64>()
                .ok()
                .filter(|seconds| (60..=30 * 86400).contains(seconds))
                .ok_or("RWORKER_WEB_OIDC_SESSION_SECONDS must be between 60 and 2592000")?,
            None => DEFAULT_SESSION_SECONDS,
        };
        let key = session_key(
            env_value("RWORKER_WEB_OIDC_SESSION_KEY_FILE").as_deref(),
            std::env::var("STATE_DIRECTORY").ok().as_deref(),
        )?;
        Ok(Some(Self {
            issuer,
            client_id,
            client_secret,
            origin,
            scopes,
            users: env_list("RWORKER_WEB_OIDC_ALLOWED_USERS"),
            groups: env_list("RWORKER_WEB_OIDC_ALLOWED_GROUPS"),
            session_seconds,
            key,
        }))
    }
}

impl Oidc {
    pub(super) fn new(mut config: Config, http: Http) -> Result<Self, String> {
        config.origin = config.origin.trim_end_matches('/').to_owned();
        let origin = &config.origin;
        if !crate::server::http::transport_allowed(origin) || origin.matches('/').count() != 2 {
            return Err("the console origin must be an HTTPS origin without a path".to_owned());
        }
        if !crate::server::http::transport_allowed(&config.issuer) {
            return Err("the issuer URL must use HTTPS".to_owned());
        }
        IssuerUrl::new(config.issuer.clone())
            .map_err(|error| format!("the issuer URL: {error}"))?;
        if config.users.is_empty() && config.groups.is_empty() {
            return Err(
                "set RWORKER_WEB_OIDC_ALLOWED_USERS or RWORKER_WEB_OIDC_ALLOWED_GROUPS: without either nobody may sign in"
                    .to_owned(),
            );
        }
        let policy = {
            let text = format!(
                "{}\0{}\0{}",
                config.users.join("\u{1}"),
                config.groups.join("\u{1}"),
                config.client_id
            );
            hex(&digest::digest(&digest::SHA256, text.as_bytes()).as_ref()[..8])
        };
        let key = hmac::Key::new(hmac::HMAC_SHA256, &config.key);
        Ok(Self {
            config,
            key,
            policy,
            http,
            provider: Mutex::new(None),
        })
    }

    pub(super) fn origin(&self) -> &str {
        &self.config.origin
    }

    /// Whether `user` and `groups` (as the provider names them) may sign in.
    fn permits(&self, user: &str, groups: &[String]) -> bool {
        self.config.users.iter().any(|entry| same_name(entry, user))
            || self
                .config
                .groups
                .iter()
                .any(|entry| groups.iter().any(|group| same_name(entry, group)))
    }

    fn seal(&self, purpose: &str, payload: &[u8]) -> String {
        let body = b64(payload);
        let tag = hmac::sign(&self.key, format!("{purpose}.{body}").as_bytes());
        format!("{body}.{}", b64(tag.as_ref()))
    }

    fn unseal(&self, purpose: &str, token: &str) -> Option<Vec<u8>> {
        let (body, tag) = token.split_once('.')?;
        let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
        hmac::verify(&self.key, format!("{purpose}.{body}").as_bytes(), &tag).ok()?;
        URL_SAFE_NO_PAD.decode(body).ok()
    }

    pub(super) fn session_token(&self, user: &str, now: u64) -> String {
        let claims = SessionClaims {
            u: user.to_owned(),
            e: now + self.config.session_seconds,
            p: self.policy.clone(),
        };
        self.seal(
            SESSION_PURPOSE,
            &serde_json::to_vec(&claims).unwrap_or_default(),
        )
    }

    /// The user a valid, unexpired session cookie belongs to.
    pub(super) fn session_user(&self, token: &str, now: u64) -> Option<String> {
        let claims: SessionClaims =
            serde_json::from_slice(&self.unseal(SESSION_PURPOSE, token)?).ok()?;
        (claims.e > now && claims.p == self.policy).then_some(claims.u)
    }

    fn client(&self, provider: &Provider) -> Result<Client, LoginError> {
        let redirect = RedirectUrl::new(format!("{}{CALLBACK_PATH}", self.config.origin))
            .map_err(|_| LoginError::Unavailable)?;
        Ok(CoreClient::from_provider_metadata(
            provider.metadata.clone(),
            ClientId::new(self.config.client_id.clone()),
            Some(ClientSecret::new(self.config.client_secret.clone())),
        )
        .set_redirect_uri(redirect))
    }

    /// The provider's discovery document and keys, fetched again when older
    /// than `max_age`; a provider that cannot be reached keeps serving the
    /// copy we have.
    fn provider(&self, max_age: Duration) -> Result<Arc<Provider>, LoginError> {
        let mut cached = lock(&self.provider);
        if let Some(provider) = cached.as_ref()
            && provider.fetched.elapsed() < max_age
        {
            return Ok(Arc::clone(provider));
        }
        let issuer =
            IssuerUrl::new(self.config.issuer.clone()).map_err(|_| LoginError::Unavailable)?;
        let http = self.http;
        match Metadata::discover(&issuer, &http) {
            Ok(metadata) => {
                let end_session = metadata
                    .additional_metadata()
                    .end_session_endpoint
                    .clone()
                    .filter(|url| crate::server::http::transport_allowed(url));
                let provider = Arc::new(Provider {
                    metadata,
                    end_session,
                    fetched: Instant::now(),
                });
                *cached = Some(Arc::clone(&provider));
                Ok(provider)
            }
            Err(error) => {
                eprintln!("console sign-in: discovery failed: {error}");
                cached.clone().ok_or(LoginError::Unavailable)
            }
        }
    }

    /// Starts a login: the provider's authorization URL, and the cookie that
    /// ties the answer to this browser.
    pub(super) fn begin(&self, return_to: &str, now: u64) -> Result<(String, String), LoginError> {
        let provider = self.provider(PROVIDER_FRESH)?;
        let client = self.client(&provider)?;
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let mut request = client
            .authorize_url(
                AuthenticationFlow::<CoreResponseType>::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(challenge);
        for scope in self.config.scopes.iter().filter(|scope| *scope != "openid") {
            request = request.add_scope(Scope::new(scope.clone()));
        }
        let (url, state, nonce) = request.url();
        let flow = FlowClaims {
            s: state.secret().clone(),
            n: nonce.secret().clone(),
            v: verifier.secret().clone(),
            r: return_to.to_owned(),
            e: now + FLOW_SECONDS,
        };
        let cookie = self.seal(FLOW_PURPOSE, &serde_json::to_vec(&flow).unwrap_or_default());
        Ok((url.to_string(), cookie))
    }

    /// Completes a login: checks `state` against the flow cookie, trades the
    /// code (with the PKCE verifier) for tokens, verifies the ID token and
    /// decides whether the user may use the console.
    pub(super) fn finish(
        &self,
        code: &str,
        state: &str,
        flow_cookie: Option<&str>,
        now: u64,
    ) -> Result<Login, LoginError> {
        let flow: FlowClaims = flow_cookie
            .and_then(|cookie| self.unseal(FLOW_PURPOSE, cookie))
            .and_then(|payload| serde_json::from_slice(&payload).ok())
            .ok_or(LoginError::Invalid)?;
        let matches = flow.s.len() == state.len()
            && flow
                .s
                .bytes()
                .zip(state.bytes())
                .fold(0, |diff, (a, b)| diff | (a ^ b))
                == 0;
        if flow.e <= now || !matches {
            return Err(LoginError::Invalid);
        }
        let provider = self.provider(PROVIDER_FRESH)?;
        let client = self.client(&provider)?;
        let http = self.http;
        let response = client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|error| {
                eprintln!("console sign-in: {error}");
                LoginError::Unavailable
            })?
            .set_pkce_verifier(PkceCodeVerifier::new(flow.v.clone()))
            .request(&http)
            .map_err(|error| {
                eprintln!("console sign-in: token request failed: {error}");
                LoginError::Unavailable
            })?;
        let id_token = response.extra_fields().id_token().ok_or_else(|| {
            eprintln!("console sign-in: the provider returned no ID token");
            LoginError::Unavailable
        })?;
        let nonce = Nonce::new(flow.n.clone());
        let identity = match identity_of(&client, id_token, &nonce) {
            Ok(identity) => identity,
            Err(first) => {
                // A rotated signing key: look at the keys once more.
                let refreshed = lock(&self.provider)
                    .as_ref()
                    .is_none_or(|current| current.fetched.elapsed() >= PROVIDER_RETRY);
                let retried = refreshed
                    .then(|| self.provider(PROVIDER_RETRY).ok())
                    .flatten()
                    .and_then(|provider| self.client(&provider).ok())
                    .map(|client| identity_of(&client, id_token, &nonce));
                match retried {
                    Some(Ok(identity)) => identity,
                    _ => {
                        eprintln!("console sign-in: the ID token was refused: {first}");
                        return Err(LoginError::Unavailable);
                    }
                }
            }
        };
        if !self.permits(&identity.user, &identity.groups) {
            eprintln!(
                "console sign-in: {} is not allowed to use the console",
                identity.user
            );
            return Err(LoginError::Denied);
        }
        Ok(Login {
            cookie: self.session_token(&identity.user, now),
            user: identity.user,
            return_to: safe_return(Some(&flow.r)),
        })
    }

    /// Where the browser goes to end the provider's session too, if the
    /// provider has such an endpoint.
    fn end_session_url(&self) -> Option<String> {
        let provider = self.provider(PROVIDER_FRESH).ok()?;
        let mut url = Url::parse(provider.end_session.as_deref()?).ok()?;
        url.query_pairs_mut()
            .append_pair("client_id", &self.config.client_id)
            .append_pair(
                "post_logout_redirect_uri",
                &format!("{}{SIGNED_OUT_PATH}", self.config.origin),
            );
        Some(url.to_string())
    }
}

/// Verifies the ID token (signature against the provider's keys, issuer,
/// audience, expiry and nonce) and reads who it is about.
fn identity_of(client: &Client, id_token: &CoreIdToken, nonce: &Nonce) -> Result<Identity, String> {
    let verifier = client.id_token_verifier();
    let claims = id_token
        .claims(&verifier, nonce)
        .map_err(|error| error.to_string())?;
    let user = claims
        .preferred_username()
        .map(|name| name.as_str().to_owned())
        .unwrap_or_default();
    // The signature is verified, so the payload can be read for the claims
    // the typed API does not model.
    let serialized = serde_json::to_value(id_token).map_err(|error| error.to_string())?;
    let payload = serialized
        .as_str()
        .and_then(|jwt| jwt.split('.').nth(1))
        .and_then(|payload| URL_SAFE_NO_PAD.decode(payload).ok())
        .and_then(|payload| serde_json::from_slice::<serde_json::Value>(&payload).ok())
        .ok_or("unreadable ID token")?;
    let groups = payload
        .get("groups")
        .and_then(|groups| groups.as_array())
        .map(|groups| {
            groups
                .iter()
                .filter_map(|group| group.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Ok(Identity { user, groups })
}

/// One HTTP call through curl: the request (credentials in it) goes in on
/// stdin, never in the process arguments. Redirects are not followed.
fn curl(request: HttpRequest) -> Result<HttpResponse, HttpError> {
    let fail = |what: String| HttpError(format!("HTTP {}: {what}", request.method()));
    let url = request.uri().to_string();
    if !crate::server::http::transport_allowed(&url) {
        return Err(fail("refusing a non-HTTPS URL".to_owned()));
    }
    let quoted = crate::server::http::quoted;
    let mut config = Vec::new();
    let mut put = |line: String| {
        config.extend_from_slice(line.as_bytes());
        config.push(b'\n');
    };
    put(format!("url = {}", quoted(&url)));
    put(format!("request = {}", quoted(request.method().as_str())));
    for (name, value) in request.headers() {
        let value = value
            .to_str()
            .map_err(|_| fail(format!("invalid {name} header")))?;
        put(format!("header = {}", quoted(&format!("{name}: {value}"))));
    }
    if !request.body().is_empty() {
        let body = std::str::from_utf8(request.body()).map_err(|_| fail("invalid body".into()))?;
        put(format!("data-raw = {}", quoted(body)));
    }
    put("write-out = \"\\n%{content_type}\\n%{http_code}\"".to_owned());
    let mut child = Command::new("curl")
        .args([
            "--disable",
            "--silent",
            "--connect-timeout",
            "5",
            "--max-time",
            "20",
            "--max-filesize",
            "1048576",
            "--proto",
            "=https,http",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| fail(error.to_string()))?;
    if let Some(mut stdin) = child.stdin.take()
        && let Err(error) = stdin.write_all(&config)
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(fail(error.to_string()));
    }
    let output = child
        .wait_with_output()
        .map_err(|error| fail(error.to_string()))?;
    if !output.status.success() {
        return Err(fail(format!("curl {}", output.status)));
    }
    let mut parts = output.stdout.rsplitn(3, |byte| *byte == b'\n');
    let status = parts.next().unwrap_or_default();
    let content_type = parts.next().unwrap_or_default();
    let body = parts.next().unwrap_or_default().to_vec();
    let status = std::str::from_utf8(status)
        .ok()
        .and_then(|status| status.trim().parse::<u16>().ok())
        .ok_or_else(|| fail("no status".to_owned()))?;
    let mut response = axum::http::Response::builder().status(status);
    if let Ok(content_type) = std::str::from_utf8(content_type)
        && !content_type.is_empty()
    {
        response = response.header(header::CONTENT_TYPE, content_type);
    }
    response.body(body).map_err(|error| fail(error.to_string()))
}

/// `None`: sign-in is not configured. `Some(Err)`: it is, but unusable, so
/// the console answers with the reason instead of silently skipping it.
fn state() -> Option<&'static Result<Oidc, String>> {
    static STATE: OnceLock<Option<Result<Oidc, String>>> = OnceLock::new();
    STATE
        .get_or_init(|| {
            Config::from_env()
                .and_then(|config| config.map(|config| Oidc::new(config, curl)).transpose())
                .transpose()
        })
        .as_ref()
}

/// Reads the configuration now, so a mistake shows when the server starts.
pub(super) fn init() {
    if let Some(Err(error)) = state() {
        eprintln!("console sign-in is disabled: {error}");
    }
}

pub(super) fn enabled() -> bool {
    state().is_some()
}

/// The `login` field of a 401 reply: where the frontend sends the browser.
pub(super) fn login_path() -> Option<&'static str> {
    enabled().then_some(LOGIN_PATH)
}

/// The user of the request's session cookie, when sign-in is on and the
/// cookie is valid.
pub(super) fn session_user(headers: &HeaderMap) -> Option<String> {
    let Some(Ok(oidc)) = state() else {
        return None;
    };
    oidc.session_user(cookie_value(headers, SESSION_COOKIE)?, unix_now())
}

/// `Some(Ok)` for a valid session, `Some(Err)` for one used from another
/// origin, `None` when there is no (valid) session to decide on.
pub(super) fn session_check(headers: &HeaderMap) -> Option<Result<(), Failure>> {
    let Some(Ok(oidc)) = state() else {
        return None;
    };
    session_check_with(oidc, headers, unix_now())
}

fn session_check_with(oidc: &Oidc, headers: &HeaderMap, now: u64) -> Option<Result<(), Failure>> {
    oidc.session_user(cookie_value(headers, SESSION_COOKIE)?, now)?;
    // A cookie travels with cross-site requests too (SameSite=Lax lets
    // top-level navigations through): refuse writes from another origin.
    let foreign = headers
        .get(header::ORIGIN)
        .is_some_and(|origin| origin.as_bytes() != oidc.origin().as_bytes());
    Some(if foreign {
        Err((StatusCode::FORBIDDEN, "Invalid request origin."))
    } else {
        Ok(())
    })
}

/// The sign-out URL to hand to the frontend for a signed-in session.
pub(super) fn sign_out_url() -> Option<String> {
    let Some(Ok(oidc)) = state() else {
        return None;
    };
    Some(format!("{}{LOGOUT_PATH}", oidc.origin()))
}

fn redirect(location: &str) -> Response {
    match HeaderValue::from_str(location) {
        Ok(location) => (
            StatusCode::FOUND,
            [
                (header::LOCATION, location),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
        )
            .into_response(),
        Err(_) => page(StatusCode::BAD_GATEWAY, "Invalid redirect.", None),
    }
}

/// The browser's way to the login for `target`, a path with its query.
pub(super) fn login_redirect(target: &str) -> Response {
    let query: String = form_urlencoded::Serializer::new(String::new())
        .append_pair("return", target)
        .finish();
    redirect(&format!("{LOGIN_PATH}?{query}"))
}

/// A minimal page: the console's content security policy allows no styles.
fn page(status: StatusCode, message: &str, link: Option<(&str, &str)>) -> Response {
    let link = link.map_or_else(String::new, |(href, text)| {
        format!("<p><a href=\"{href}\">{text}</a></p>")
    });
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        format!(
            "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>rworker</title><h1>rworker</h1><p>{message}</p>{link}"
        ),
    )
        .into_response()
}

fn set_cookie(response: &mut Response, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

fn query_param(query: &Option<String>, name: &str) -> Option<String> {
    form_urlencoded::parse(query.as_deref()?.as_bytes())
        .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
}

fn handle() -> Result<&'static Oidc, Response> {
    match state() {
        Some(Ok(oidc)) => Ok(oidc),
        Some(Err(_)) => Err(page(
            StatusCode::SERVICE_UNAVAILABLE,
            "Sign-in is misconfigured. See the controller log.",
            None,
        )),
        None => Err(page(StatusCode::NOT_FOUND, "Sign-in is not enabled.", None)),
    }
}

async fn login(RawQuery(query): RawQuery) -> Response {
    let oidc = match handle() {
        Ok(oidc) => oidc,
        Err(response) => return response,
    };
    let return_to = safe_return(query_param(&query, "return").as_deref());
    match tokio::task::spawn_blocking(move || oidc.begin(&return_to, unix_now())).await {
        Ok(Ok((url, cookie))) => {
            let mut response = redirect(&url);
            set_cookie(
                &mut response,
                &cookie_header(FLOW_COOKIE, &cookie, FLOW_SECONDS),
            );
            response
        }
        Ok(Err(error)) => page(error.status(), error.message(), None),
        Err(_) => page(StatusCode::INTERNAL_SERVER_ERROR, "Sign-in failed.", None),
    }
}

async fn callback(RawQuery(query): RawQuery, headers: HeaderMap) -> Response {
    let oidc = match handle() {
        Ok(oidc) => oidc,
        Err(response) => return response,
    };
    let clear = cookie_header(FLOW_COOKIE, "", 0);
    let mut response = if query_param(&query, "error").is_some() {
        page(
            StatusCode::FORBIDDEN,
            "The identity provider refused the sign-in.",
            Some((LOGIN_PATH, "Try again")),
        )
    } else {
        let (Some(code), Some(state)) = (query_param(&query, "code"), query_param(&query, "state"))
        else {
            let mut response = page(
                StatusCode::BAD_REQUEST,
                "Invalid sign-in response.",
                Some((LOGIN_PATH, "Try again")),
            );
            set_cookie(&mut response, &clear);
            return response;
        };
        let flow = cookie_value(&headers, FLOW_COOKIE).map(str::to_owned);
        let result = tokio::task::spawn_blocking(move || {
            oidc.finish(&code, &state, flow.as_deref(), unix_now())
        })
        .await;
        match result {
            Ok(Ok(login)) => {
                eprintln!("console sign-in: {} signed in", login.user);
                let mut response = redirect(&login.return_to);
                set_cookie(
                    &mut response,
                    &cookie_header(SESSION_COOKIE, &login.cookie, oidc.config.session_seconds),
                );
                response
            }
            Ok(Err(error)) => page(
                error.status(),
                error.message(),
                (error != LoginError::Denied).then_some((LOGIN_PATH, "Try again")),
            ),
            Err(_) => page(StatusCode::INTERNAL_SERVER_ERROR, "Sign-in failed.", None),
        }
    };
    set_cookie(&mut response, &clear);
    response
}

async fn logout() -> Response {
    let oidc = match handle() {
        Ok(oidc) => oidc,
        Err(response) => return response,
    };
    let target = tokio::task::spawn_blocking(move || oidc.end_session_url())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| SIGNED_OUT_PATH.to_owned());
    let mut response = redirect(&target);
    set_cookie(&mut response, &cookie_header(SESSION_COOKIE, "", 0));
    response
}

async fn signed_out() -> Response {
    page(
        StatusCode::OK,
        "You are signed out.",
        Some((LOGIN_PATH, "Sign in again")),
    )
}

pub(super) fn routes() -> Router<PathBuf> {
    Router::new()
        .route(LOGIN_PATH, get(login))
        .route(CALLBACK_PATH, get(callback))
        .route(LOGOUT_PATH, get(logout))
        .route(SIGNED_OUT_PATH, get(signed_out))
}

/// The page's own `/auth/login?return=...` target for a request URI.
pub(super) fn target_of(uri: &Uri) -> String {
    uri.path_and_query()
        .map_or_else(|| "/".to_owned(), |target| target.as_str().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::routing::post;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    const CLIENT_ID: &str = "rworker-console";
    const CLIENT_SECRET: &str = "s3cret-value-for-the-tests";
    const ORIGIN: &str = "https://control.example.com";

    struct Grant {
        challenge: String,
        nonce: String,
        overrides: Value,
        foreign_key: bool,
    }

    /// An identity provider in this process: discovery, keys (ES256) and a
    /// token endpoint that checks the client login and the PKCE verifier.
    struct Provider {
        issuer: String,
        key: EcdsaKeyPair,
        other_key: EcdsaKeyPair,
        grants: Mutex<HashMap<String, Grant>>,
    }

    fn generate() -> EcdsaKeyPair {
        let rng = SystemRandom::new();
        let document = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .expect("a key pair");
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, document.as_ref(), &rng)
            .expect("a key pair")
    }

    fn sign(provider: &Provider, claims: &Value, foreign: bool) -> String {
        let header = json!({"alg": "ES256", "typ": "JWT", "kid": "test-key"});
        let input = format!(
            "{}.{}",
            b64(header.to_string().as_bytes()),
            b64(claims.to_string().as_bytes())
        );
        let key = if foreign {
            &provider.other_key
        } else {
            &provider.key
        };
        let signature = key
            .sign(&SystemRandom::new(), input.as_bytes())
            .expect("a signature");
        format!("{input}.{}", b64(signature.as_ref()))
    }

    fn answer(status: StatusCode, body: &Value) -> Response {
        (
            status,
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response()
    }

    async fn discovery(State(provider): State<Arc<Provider>>) -> Response {
        let issuer = &provider.issuer;
        answer(
            StatusCode::OK,
            &json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{issuer}/authorize"),
                "token_endpoint": format!("{issuer}/token"),
                "jwks_uri": format!("{issuer}/jwks"),
                "end_session_endpoint": format!("{issuer}/logout"),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["ES256"],
            }),
        )
    }

    async fn jwks(State(provider): State<Arc<Provider>>) -> Response {
        let public = provider.key.public_key().as_ref();
        answer(
            StatusCode::OK,
            &json!({"keys": [{
                "kty": "EC", "crv": "P-256", "use": "sig", "alg": "ES256", "kid": "test-key",
                "x": b64(&public[1..33]), "y": b64(&public[33..65]),
            }]}),
        )
    }

    async fn token(
        State(provider): State<Arc<Provider>>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let refuse = |error: &str| answer(StatusCode::BAD_REQUEST, &json!({"error": error}));
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD
                .encode(format!("{CLIENT_ID}:{CLIENT_SECRET}"))
        );
        if headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            != Some(&expected)
        {
            return refuse("invalid_client");
        }
        let form: HashMap<String, String> = form_urlencoded::parse(&body)
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        let redirect = format!("{ORIGIN}{CALLBACK_PATH}");
        if form.get("grant_type").map(String::as_str) != Some("authorization_code")
            || form.get("redirect_uri") != Some(&redirect)
        {
            return refuse("invalid_request");
        }
        let grant = lock(&provider.grants).remove(form.get("code").map_or("", String::as_str));
        let Some(grant) = grant else {
            return refuse("invalid_grant");
        };
        let verifier = form.get("code_verifier").map_or("", String::as_str);
        if b64(digest::digest(&digest::SHA256, verifier.as_bytes()).as_ref()) != grant.challenge {
            return refuse("invalid_grant");
        }
        let now = unix_now();
        let mut claims = json!({
            "iss": provider.issuer, "sub": "user-1", "aud": CLIENT_ID,
            "iat": now, "exp": now + 300, "nonce": grant.nonce,
            "preferred_username": "alice@id.example.com",
            "groups": ["admins@id.example.com", "staff@id.example.com"],
        });
        for (key, value) in grant.overrides.as_object().into_iter().flatten() {
            claims[key] = value.clone();
        }
        answer(
            StatusCode::OK,
            &json!({
                "access_token": "unused", "token_type": "Bearer",
                "id_token": sign(&provider, &claims, grant.foreign_key),
            }),
        )
    }

    fn provider() -> Arc<Provider> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.set_nonblocking(true).expect("non-blocking");
        let provider = Arc::new(Provider {
            issuer: format!(
                "http://127.0.0.1:{}",
                listener.local_addr().expect("addr").port()
            ),
            key: generate(),
            other_key: generate(),
            grants: Mutex::new(HashMap::new()),
        });
        let router = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .with_state(Arc::clone(&provider));
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime")
                .block_on(async {
                    let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
                    let _ = axum::serve(listener, router).await;
                });
        });
        provider
    }

    /// A blocking HTTP/1.1 client for the plain-HTTP provider above, so the
    /// tests need neither curl nor the network.
    fn tcp_http(request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let failed = |error: &dyn std::fmt::Display| HttpError(error.to_string());
        let authority = request
            .uri()
            .authority()
            .ok_or_else(|| failed(&"no host"))?;
        let mut stream = TcpStream::connect(authority.as_str()).map_err(|e| failed(&e))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| failed(&e))?;
        let target = request
            .uri()
            .path_and_query()
            .map_or("/", |target| target.as_str());
        let mut text = format!(
            "{} {target} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nContent-Length: {}\r\n",
            request.method(),
            request.body().len()
        );
        for (name, value) in request.headers() {
            text.push_str(&format!(
                "{name}: {}\r\n",
                value.to_str().map_err(|e| failed(&e))?
            ));
        }
        text.push_str("\r\n");
        stream.write_all(text.as_bytes()).map_err(|e| failed(&e))?;
        stream.write_all(request.body()).map_err(|e| failed(&e))?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).map_err(|e| failed(&e))?;
        let split = reply
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or_else(|| failed(&"no headers"))?;
        let head = String::from_utf8_lossy(&reply[..split]).into_owned();
        let status: u16 = head
            .split_whitespace()
            .nth(1)
            .and_then(|status| status.parse().ok())
            .ok_or_else(|| failed(&"no status"))?;
        let mut response = axum::http::Response::builder().status(status);
        if head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
        {
            return Err(failed(&"chunked replies are not supported here"));
        }
        for line in head.lines().skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                response = response.header(name.trim(), value.trim());
            }
        }
        response
            .body(reply[split + 4..].to_vec())
            .map_err(|e| failed(&e))
    }

    fn oidc(provider: &Provider, users: &[&str], groups: &[&str]) -> Oidc {
        oidc_over(provider, users, groups, tcp_http)
    }

    fn oidc_over(provider: &Provider, users: &[&str], groups: &[&str], http: Http) -> Oidc {
        let own = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
        Oidc::new(
            Config {
                issuer: provider.issuer.clone(),
                client_id: CLIENT_ID.to_owned(),
                client_secret: CLIENT_SECRET.to_owned(),
                origin: format!("{ORIGIN}/"),
                scopes: DEFAULT_SCOPES.split(' ').map(str::to_owned).collect(),
                users: own(users),
                groups: own(groups),
                session_seconds: 3600,
                key: vec![7; 32],
            },
            http,
        )
        .expect("a valid configuration")
    }

    fn query(url: &str) -> HashMap<String, String> {
        Url::parse(url)
            .expect("a URL")
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    }

    /// The whole flow: what the browser does between the console and the
    /// provider is played by the test.
    fn sign_in(
        provider: &Provider,
        oidc: &Oidc,
        overrides: Value,
        foreign_key: bool,
    ) -> Result<Login, LoginError> {
        let now = unix_now();
        let (url, flow) = oidc.begin("/workers?view=jobs", now)?;
        let params = query(&url);
        let code = format!("code-{}", params["state"]);
        lock(&provider.grants).insert(
            code.clone(),
            Grant {
                challenge: params["code_challenge"].clone(),
                nonce: params["nonce"].clone(),
                overrides,
                foreign_key,
            },
        );
        oidc.finish(&code, &params["state"], Some(&flow), now)
    }

    #[test]
    fn the_authorization_request_is_by_the_book() {
        let provider = provider();
        let oidc = oidc(&provider, &["alice"], &[]);
        let (url, flow) = oidc.begin("/", unix_now()).expect("a login");
        assert!(url.starts_with(&format!("{}/authorize?", provider.issuer)));
        let params = query(&url);
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["client_id"], CLIENT_ID);
        assert_eq!(params["redirect_uri"], format!("{ORIGIN}/auth/callback"));
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(params["scope"], "openid profile groups_name");
        assert!(params["state"].len() >= 16 && params["nonce"].len() >= 16);
        // Two logins never share secrets.
        let (other, other_flow) = oidc.begin("/", unix_now()).expect("a login");
        let other = query(&other);
        assert_ne!(params["state"], other["state"]);
        assert_ne!(params["nonce"], other["nonce"]);
        assert_ne!(params["code_challenge"], other["code_challenge"]);
        assert_ne!(flow, other_flow);
        // The cookie holds the verifier, but is signed: it cannot be edited.
        assert!(oidc.unseal(FLOW_PURPOSE, &flow).is_some());
        let tampered = format!("{}x{}", &flow[..4], &flow[4..]);
        assert!(oidc.unseal(FLOW_PURPOSE, &tampered).is_none());
    }

    #[test]
    fn a_member_of_an_allowed_group_signs_in() {
        let provider = provider();
        // `admins` is the short name, the token carries `admins@id.example.com`.
        let oidc = oidc(&provider, &[], &["admins"]);
        let login = sign_in(&provider, &oidc, json!({}), false).expect("signed in");
        assert_eq!(login.user, "alice@id.example.com");
        assert_eq!(login.return_to, "/workers?view=jobs");
        let now = unix_now();
        assert_eq!(
            oidc.session_user(&login.cookie, now).as_deref(),
            Some("alice@id.example.com")
        );
        assert_eq!(oidc.session_user(&login.cookie, now + 3601), None);
    }

    #[test]
    fn an_allowed_user_signs_in_by_either_name_form() {
        let provider = provider();
        for entry in ["alice", "alice@id.example.com"] {
            let oidc = oidc(&provider, &[entry], &[]);
            assert!(
                sign_in(&provider, &oidc, json!({}), false).is_ok(),
                "{entry}"
            );
        }
    }

    #[test]
    fn everyone_else_is_denied() {
        let provider = provider();
        let oidc = oidc(&provider, &["bob"], &["wheel"]);
        assert_eq!(
            sign_in(&provider, &oidc, json!({}), false).err(),
            Some(LoginError::Denied)
        );
        let oidc = self::oidc(&provider, &["alice@other.example.org"], &[]);
        assert_eq!(
            sign_in(&provider, &oidc, json!({"groups": []}), false).err(),
            Some(LoginError::Denied)
        );
        // No username claim and no matching group.
        let oidc = self::oidc(&provider, &["alice"], &[]);
        assert_eq!(
            sign_in(&provider, &oidc, json!({"preferred_username": null}), false).err(),
            Some(LoginError::Denied)
        );
    }

    #[test]
    fn a_bad_id_token_is_refused() {
        let provider = provider();
        let oidc = oidc(&provider, &["alice"], &[]);
        let now = unix_now();
        for (what, overrides, foreign) in [
            ("nonce", json!({"nonce": "somebody-elses"}), false),
            ("audience", json!({"aud": "another-client"}), false),
            ("issuer", json!({"iss": "https://id.example.net"}), false),
            (
                "expiry",
                json!({"exp": now - 3600, "iat": now - 7200}),
                false,
            ),
            ("signature", json!({}), true),
        ] {
            assert_eq!(
                sign_in(&provider, &oidc, overrides, foreign).err(),
                Some(LoginError::Unavailable),
                "{what}"
            );
        }
        // ...and the good one still works afterwards.
        assert!(sign_in(&provider, &oidc, json!({}), false).is_ok());
    }

    #[test]
    fn the_provider_checks_the_pkce_verifier() {
        let provider = provider();
        let oidc = oidc(&provider, &["alice"], &[]);
        let now = unix_now();
        let (url, flow) = oidc.begin("/", now).expect("a login");
        let params = query(&url);
        lock(&provider.grants).insert(
            "code".to_owned(),
            Grant {
                challenge: b64(b"a challenge for another verifier"),
                nonce: params["nonce"].clone(),
                overrides: json!({}),
                foreign_key: false,
            },
        );
        assert_eq!(
            oidc.finish("code", &params["state"], Some(&flow), now)
                .err(),
            Some(LoginError::Unavailable)
        );
    }

    #[test]
    fn a_login_must_come_back_to_the_browser_that_started_it() {
        let provider = provider();
        let oidc = oidc(&provider, &["alice"], &[]);
        let now = unix_now();
        let (url, flow) = oidc.begin("/", now).expect("a login");
        let state = query(&url)["state"].clone();
        let finish =
            |state: &str, flow: Option<&str>, at: u64| oidc.finish("code", state, flow, at).err();
        assert_eq!(finish(&state, None, now), Some(LoginError::Invalid));
        assert_eq!(
            finish("other-state", Some(&flow), now),
            Some(LoginError::Invalid)
        );
        assert_eq!(
            finish(&state, Some(&flow), now + 601),
            Some(LoginError::Invalid)
        );
        // A session cookie is not a login cookie.
        let session = oidc.session_token("alice", now);
        assert_eq!(
            finish(&state, Some(&session), now),
            Some(LoginError::Invalid)
        );
    }

    #[test]
    fn cookies_are_signed_and_expire() {
        let provider = provider();
        let oidc = oidc(&provider, &["alice"], &[]);
        let token = oidc.session_token("alice", 1000);
        assert_eq!(oidc.session_user(&token, 1000).as_deref(), Some("alice"));
        assert_eq!(oidc.session_user(&token, 4599).as_deref(), Some("alice"));
        assert_eq!(oidc.session_user(&token, 4600), None);
        let (body, tag) = token.split_once('.').expect("a body and a tag");
        let forged = SessionClaims {
            u: "root".to_owned(),
            e: 9_999_999_999,
            p: oidc.policy.clone(),
        };
        let forged = b64(&serde_json::to_vec(&forged).expect("json"));
        assert_eq!(oidc.session_user(&format!("{forged}.{tag}"), 1000), None);
        assert_eq!(oidc.session_user(&format!("{body}."), 1000), None);
        assert_eq!(oidc.session_user("garbage", 1000), None);
        // Another key does not verify it.
        let mut config = Config {
            issuer: provider.issuer.clone(),
            client_id: CLIENT_ID.to_owned(),
            client_secret: CLIENT_SECRET.to_owned(),
            origin: ORIGIN.to_owned(),
            scopes: vec![],
            users: vec!["alice".to_owned()],
            groups: vec![],
            session_seconds: 3600,
            key: vec![8; 32],
        };
        let other = Oidc::new(Config { ..config }, tcp_http).expect("valid");
        assert_eq!(other.session_user(&token, 1000), None);
        // Changing who may sign in ends the sessions of the old policy.
        config = Config {
            issuer: provider.issuer.clone(),
            client_id: CLIENT_ID.to_owned(),
            client_secret: CLIENT_SECRET.to_owned(),
            origin: ORIGIN.to_owned(),
            scopes: vec![],
            users: vec!["alice".to_owned(), "bob".to_owned()],
            groups: vec![],
            session_seconds: 3600,
            key: vec![7; 32],
        };
        let wider = Oidc::new(config, tcp_http).expect("valid");
        assert_eq!(wider.session_user(&token, 1000), None);
    }

    #[test]
    fn a_session_is_refused_from_another_origin() {
        let provider = provider();
        let oidc = oidc(&provider, &["alice"], &[]);
        let token = oidc.session_token("alice", 1000);
        let mut headers = HeaderMap::new();
        assert!(session_check_with(&oidc, &headers, 1000).is_none());
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("a=b; {SESSION_COOKIE}={token}")).expect("a header"),
        );
        assert_eq!(session_check_with(&oidc, &headers, 1000), Some(Ok(())));
        assert!(session_check_with(&oidc, &headers, 99_999).is_none());
        headers.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        assert_eq!(session_check_with(&oidc, &headers, 1000), Some(Ok(())));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example.org"),
        );
        assert!(matches!(
            session_check_with(&oidc, &headers, 1000),
            Some(Err((StatusCode::FORBIDDEN, _)))
        ));
    }

    #[test]
    fn signing_out_goes_to_the_providers_end_session_endpoint() {
        let provider = provider();
        let oidc = oidc(&provider, &["alice"], &[]);
        let url = oidc.end_session_url().expect("an end session URL");
        assert!(url.starts_with(&format!("{}/logout?", provider.issuer)));
        let params = query(&url);
        assert_eq!(params["client_id"], CLIENT_ID);
        assert_eq!(
            params["post_logout_redirect_uri"],
            format!("{ORIGIN}/auth/signed-out")
        );
    }

    #[test]
    fn nobody_may_sign_in_without_an_allow_list() {
        let provider = provider();
        let config = Config {
            issuer: provider.issuer.clone(),
            client_id: CLIENT_ID.to_owned(),
            client_secret: CLIENT_SECRET.to_owned(),
            origin: ORIGIN.to_owned(),
            scopes: vec![],
            users: vec![],
            groups: vec![],
            session_seconds: 3600,
            key: vec![7; 32],
        };
        assert!(Oidc::new(config, tcp_http).is_err());
    }

    #[test]
    fn the_curl_client_completes_a_login() {
        // The production client; skipped where curl is not installed.
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let provider = provider();
        let oidc = oidc_over(&provider, &["alice"], &[], curl);
        let login = sign_in(&provider, &oidc, json!({}), false).expect("signed in");
        assert_eq!(login.user, "alice@id.example.com");
        assert!(oidc.end_session_url().is_some());
        // Bad credentials at the token endpoint are an error, not a login.
        let mut wrong = oidc_over(&provider, &["alice"], &[], curl);
        wrong.config.client_secret = "wrong".to_owned();
        assert_eq!(
            sign_in(&provider, &wrong, json!({}), false).err(),
            Some(LoginError::Unavailable)
        );
    }

    #[test]
    fn the_return_path_stays_on_the_console() {
        let safe = |value: &str| safe_return(Some(value));
        assert_eq!(safe("/"), "/");
        assert_eq!(safe("/terminal?worker=adhoc-1"), "/terminal?worker=adhoc-1");
        assert_eq!(safe_return(None), "/");
        for hostile in [
            "https://evil.example.org/",
            "//evil.example.org/",
            "/\\evil.example.org",
            "evil",
            "",
            "/a b",
            "/a\nb",
            "/auth/login",
            "/auth/callback?code=x",
        ] {
            assert_eq!(safe(hostile), "/", "{hostile:?}");
        }
        assert_eq!(safe(&format!("/{}", "a".repeat(2000))), "/");
    }

    #[test]
    fn names_match_with_or_without_the_domain() {
        assert!(same_name("alice", "alice"));
        assert!(same_name("alice", "alice@id.example.com"));
        assert!(same_name("alice@id.example.com", "alice"));
        assert!(same_name("alice@id.example.com", "alice@id.example.com"));
        assert!(!same_name(
            "alice@id.example.com",
            "alice@other.example.org"
        ));
        assert!(!same_name("alice", "alice2@id.example.com"));
        assert!(!same_name("alice", "malice"));
        assert!(!same_name("", ""));
        assert!(!same_name("alice", ""));
    }

    #[test]
    fn cookies_are_read_from_any_header_line() {
        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, HeaderValue::from_static("a=1; b=2"));
        headers.append(header::COOKIE, HeaderValue::from_static("c=3"));
        assert_eq!(cookie_value(&headers, "b"), Some("2"));
        assert_eq!(cookie_value(&headers, "c"), Some("3"));
        assert_eq!(cookie_value(&headers, "d"), None);
        let set = cookie_header("n", "v", 60);
        assert!(set.contains("Secure") && set.contains("HttpOnly") && set.contains("SameSite=Lax"));
        assert!(set.contains("Max-Age=60") && set.contains("Path=/"));
    }

    #[test]
    fn the_session_key_is_generated_once_and_kept() {
        let directory = std::env::temp_dir().join(format!("rworker-oidc-{}", unix_now()));
        std::fs::create_dir_all(&directory).expect("a directory");
        let path = directory.to_str().expect("utf-8");
        let first = session_key(None, Some(path)).expect("a key");
        assert!(first.len() >= 32);
        assert_eq!(session_key(None, Some(path)).expect("a key"), first);
        let mode = std::fs::metadata(directory.join("web-session.key"))
            .expect("the key file")
            .permissions();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(mode.mode() & 0o777, 0o600);
        assert!(session_key(None, None).is_err());
        let short = directory.join("short");
        std::fs::write(&short, "too short").expect("a file");
        assert!(session_key(short.to_str(), None).is_err());
        let _ = std::fs::remove_dir_all(&directory);
    }
}
