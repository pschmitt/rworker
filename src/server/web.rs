//! The embedded operator console. Replies use the same commands as the CLI.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Request, State, ws::WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tokio::sync::Semaphore;
use tower_http::compression::CompressionLayer;

mod creates;
mod log_stream;
mod oidc;
mod terminal;

const MAX_OUTPUT: u64 = 2 * 1024 * 1024;
static REQUESTS: Semaphore = Semaphore::const_new(8);
/// How long a request waits for a free slot before the console is "busy".
const QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
/// Open update sockets; each polls the inventory every 250 ms.
static UPDATES: Semaphore = Semaphore::const_new(32);

/// The console's ES modules, served under `/assets/modules/`. `app.js` is the
/// entry point and imports them.
const MODULES: &[(&str, &str)] = &[
    ("state.js", include_str!("../web/modules/state.js")),
    ("dom.js", include_str!("../web/modules/dom.js")),
    ("format.js", include_str!("../web/modules/format.js")),
    ("views.js", include_str!("../web/modules/views.js")),
    ("detail.js", include_str!("../web/modules/detail.js")),
    ("logs.js", include_str!("../web/modules/logs.js")),
    ("forms.js", include_str!("../web/modules/forms.js")),
    ("palette.js", include_str!("../web/modules/palette.js")),
    ("term.js", include_str!("../web/modules/term.js")),
    ("net.js", include_str!("../web/modules/net.js")),
    ("channel.js", include_str!("../web/modules/channel.js")),
    ("rowcache.js", include_str!("../web/modules/rowcache.js")),
];

type Failure = (StatusCode, &'static str);
const BAD_REQUEST: Failure = (StatusCode::BAD_REQUEST, "Invalid request.");
const BAD_NAME: Failure = (
    StatusCode::BAD_REQUEST,
    "Names use letters, digits, dots, underscores and dashes, start with a letter or digit, and have at most 128 characters.",
);
const BAD_TTL: Failure = (
    StatusCode::BAD_REQUEST,
    "The lifetime must be hours and minutes such as 2h, 90m or 1h30m.",
);
const BAD_TOPIC: Failure = (
    StatusCode::BAD_REQUEST,
    "The topic has at most 255 characters, no line breaks and does not start with a dash.",
);
const BAD_GROUP: Failure = (
    StatusCode::BAD_REQUEST,
    "A group name has at most 128 printable characters and does not start with a dash.",
);
const NOT_FOUND: Failure = (StatusCode::NOT_FOUND, "Unknown view.");

pub(super) fn routes(router: Router<PathBuf>) -> Router<PathBuf> {
    if std::env::var_os("RWORKER_WEB_TOKEN_FILE").is_none() {
        return router;
    }
    oidc::init();
    let console = pages()
        .layer(CompressionLayer::new().gzip(true).br(true))
        .merge(sockets());
    router.merge(console.layer(middleware::from_fn(security_headers)))
}

/// WebSocket routes: never compressed, and kept apart so a layer on the
/// pages cannot touch an upgrade or a stream.
fn sockets() -> Router<PathBuf> {
    Router::new()
        .merge(log_stream::routes())
        .merge(terminal::routes())
        .route("/v1/automation/workers", get(automation_workers))
        .route("/v1/ui/updates", get(updates))
}

/// Assets and JSON replies, compressed when the browser accepts it.
fn pages() -> Router<PathBuf> {
    Router::new()
        .merge(oidc::routes())
        .route(
            "/",
            get(|uri: Uri, headers: HeaderMap| async move {
                if let Some(redirect) = sign_in_redirect(&headers, &uri) {
                    return redirect;
                }
                asset(
                    &headers,
                    "text/html; charset=utf-8",
                    include_str!("../web/index.html"),
                )
            }),
        )
        .route(
            "/terminal",
            get(|uri: Uri, headers: HeaderMap| async move {
                if let Some(redirect) = sign_in_redirect(&headers, &uri) {
                    return redirect;
                }
                asset(
                    &headers,
                    "text/html; charset=utf-8",
                    include_str!("../web/terminal.html"),
                )
            }),
        )
        .route(
            "/assets/terminal.js",
            get(|headers: HeaderMap| async move {
                asset(
                    &headers,
                    "text/javascript; charset=utf-8",
                    include_str!("../web/terminal.js"),
                )
            }),
        )
        .route(
            "/assets/app.css",
            get(|headers: HeaderMap| async move {
                asset(
                    &headers,
                    "text/css; charset=utf-8",
                    include_str!("../web/app.css"),
                )
            }),
        )
        .route(
            "/assets/modules/{file}",
            get(|Path(file): Path<String>, headers: HeaderMap| async move {
                match MODULES.iter().find(|(name, _)| *name == file) {
                    Some((_, body)) => asset(&headers, "text/javascript; charset=utf-8", body),
                    None => failure(NOT_FOUND),
                }
            }),
        )
        .route(
            "/assets/app.js",
            get(|headers: HeaderMap| async move {
                asset(
                    &headers,
                    "text/javascript; charset=utf-8",
                    include_str!("../web/app.js"),
                )
            }),
        )
        .route(
            "/assets/agents.woff2",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "font/woff2"),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    include_bytes!("../web/agents.woff2").as_slice(),
                )
            }),
        )
        .route(
            "/assets/favicon.svg",
            get(|headers: HeaderMap| async move {
                asset(
                    &headers,
                    "image/svg+xml",
                    include_str!("../web/favicon.svg"),
                )
            }),
        )
        .route(
            "/assets/logo.svg",
            get(|headers: HeaderMap| async move {
                asset(&headers, "image/svg+xml", include_str!("../web/logo.svg"))
            }),
        )
        .route(
            "/assets/manifest.webmanifest",
            get(|headers: HeaderMap| async move {
                asset(
                    &headers,
                    "application/manifest+json",
                    include_str!("../web/manifest.webmanifest"),
                )
            }),
        )
        .route(
            // Under /assets/ like the rest, but allowed to control the whole
            // console, so a proxy needs no extra location for it.
            "/assets/sw.js",
            get(|headers: HeaderMap| async move {
                let mut response = asset(
                    &headers,
                    "text/javascript; charset=utf-8",
                    include_str!("../web/sw.js"),
                );
                response.headers_mut().insert(
                    header::HeaderName::from_static("service-worker-allowed"),
                    header::HeaderValue::from_static("/"),
                );
                response
            }),
        )
        .route(
            "/assets/icon-192.png",
            get(|headers: HeaderMap| async move {
                binary(&headers, "image/png", include_bytes!("../web/icon-192.png"))
            }),
        )
        .route(
            "/assets/icon-512.png",
            get(|headers: HeaderMap| async move {
                binary(&headers, "image/png", include_bytes!("../web/icon-512.png"))
            }),
        )
        .route(
            "/assets/icon-maskable-512.png",
            get(|headers: HeaderMap| async move {
                binary(
                    &headers,
                    "image/png",
                    include_bytes!("../web/icon-maskable-512.png"),
                )
            }),
        )
        .route(
            "/assets/apple-touch-icon.png",
            get(|headers: HeaderMap| async move {
                binary(
                    &headers,
                    "image/png",
                    include_bytes!("../web/apple-touch-icon.png"),
                )
            }),
        )
        .route(
            "/assets/xterm.js",
            get(|headers: HeaderMap| async move {
                asset(
                    &headers,
                    "text/javascript; charset=utf-8",
                    include_str!("../web/xterm.js"),
                )
            }),
        )
        .route(
            "/assets/xterm-fit.js",
            get(|headers: HeaderMap| async move {
                asset(
                    &headers,
                    "text/javascript; charset=utf-8",
                    include_str!("../web/xterm-fit.js"),
                )
            }),
        )
        .route(
            "/assets/xterm.css",
            get(|headers: HeaderMap| async move {
                asset(
                    &headers,
                    "text/css; charset=utf-8",
                    include_str!("../web/xterm.css"),
                )
            }),
        )
        .route(
            "/v1/automation/action",
            post(automation_action).layer(DefaultBodyLimit::max(32768)),
        )
        .route("/v1/ui/session", get(session))
        .route("/v1/ui/{view}", get(list))
        .route("/v1/ui/{view}/{worker}", get(worker_view))
        .route("/v1/ui/{view}/{worker}/{job}", get(job_view))
        .route(
            "/v1/ui/action",
            post(action).layer(DefaultBodyLimit::max(32768)),
        )
}

async fn updates(
    State(dir): State<PathBuf>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !same_origin(&headers) {
        return failure((StatusCode::FORBIDDEN, "Invalid WebSocket origin."));
    }
    // Like the log sockets: a proxy user is authorized by the headers, a
    // token holder by the first message (browsers cannot set headers).
    let check = authorized(&headers);
    if let Err(error) = check
        && error.0 != StatusCode::UNAUTHORIZED
    {
        return failure(error);
    }
    let Ok(permit) = UPDATES.try_acquire() else {
        return failure((StatusCode::SERVICE_UNAVAILABLE, "Too many update streams."));
    };
    upgrade
        .max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |mut socket| async move {
            let _permit = permit;
            if check.is_err() && !log_stream::authenticate(&mut socket).await {
                return;
            }
            super::inventory_api::stream_inventory(dir, false, Some(signals()), socket).await;
        })
        .into_response()
}

/// What the update sockets of all consoles listen to. One counter is bumped
/// on every job event the collector records (for all workers it can reach,
/// pools included), one on every event, and creates keep their own.
fn signals() -> super::inventory_api::Signals {
    static SIGNALS: std::sync::OnceLock<(
        tokio::sync::watch::Sender<u64>,
        tokio::sync::watch::Sender<u64>,
    )> = std::sync::OnceLock::new();
    let (jobs, events) = SIGNALS.get_or_init(|| {
        let (jobs, _) = tokio::sync::watch::channel(0);
        let (events, _) = tokio::sync::watch::channel(0);
        if let Some(dir) = crate::event_history::directory() {
            let (jobs, events) = (jobs.clone(), events.clone());
            std::thread::spawn(move || {
                let cursor = crate::event_history::latest_id(&dir).unwrap_or(0);
                let _ = crate::event_history::watch(&dir, cursor, |event| {
                    if let Some(event) = event {
                        events.send_modify(|count| *count += 1);
                        if event.kind.starts_with("job-") {
                            jobs.send_modify(|count| *count += 1);
                        }
                    }
                    Ok(())
                });
            });
        }
        (jobs, events)
    });
    super::inventory_api::Signals {
        jobs: Some(jobs.subscribe()),
        events: Some(events.subscribe()),
        creates: Some(creates::changes()),
    }
}

fn automation_auth(headers: &HeaderMap) -> Result<(), Failure> {
    if headers.contains_key(header::ORIGIN) {
        return Err((StatusCode::FORBIDDEN, "Use a non-browser API client."));
    }
    bearer_authorized(headers)
}

async fn automation_workers(
    State(dir): State<PathBuf>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    match automation_auth(&headers) {
        Ok(()) => super::inventory_api::upgrade_inventory(dir, true, None, upgrade),
        Err(error) => failure(error),
    }
}

async fn automation_action(headers: HeaderMap, body: Bytes) -> Response {
    let result: Result<Value, RunFailure> = async {
        automation_auth(&headers)?;
        let requested: Action = serde_json::from_slice(&body).map_err(|_| BAD_REQUEST)?;
        let (args, seconds) = requested.command()?;
        let output = run(args, seconds).await?;
        Ok(json!({"output": output}))
    }
    .await;
    match result {
        Ok(output) => reply(StatusCode::OK, output),
        Err(error) => run_failure(error),
    }
}

fn same_origin(headers: &HeaderMap) -> bool {
    let origin = std::env::var("RWORKER_WEB_ORIGIN").ok();
    headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .zip(origin.as_deref())
        .is_some_and(|(provided, configured)| provided == configured)
}

const CONSOLE_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self'; connect-src 'self'; manifest-src 'self'; worker-src 'self'; frame-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";
/// The SSH terminal document: xterm.js injects inline `<style>` elements and
/// cannot use a nonce, so only this page may, and only the console may frame it.
const TERMINAL_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; style-src-elem 'self' 'unsafe-inline'; font-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'self'; form-action 'none'";

fn policy_for(path: &str) -> &'static str {
    if path == "/terminal" {
        TERMINAL_CSP
    } else {
        CONSOLE_CSP
    }
}

/// The one place the console's security headers are set, for every route.
async fn security_headers(request: Request, next: Next) -> Response {
    let policy = policy_for(request.uri().path());
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(policy),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("no-referrer"),
    );
    response
}

fn asset(headers: &HeaderMap, content_type: &'static str, body: &'static str) -> Response {
    binary(headers, content_type, body.as_bytes())
}

/// A strong validator for a build-time asset; the body is the whole identity.
fn etag(body: &[u8]) -> String {
    let hash = body.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("\"{hash:016x}-{}\"", body.len())
}

fn binary(headers: &HeaderMap, content_type: &'static str, body: &'static [u8]) -> Response {
    let tag = etag(body);
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|given| given.split(',').any(|item| item.trim() == tag));
    let common = [(header::CACHE_CONTROL, "no-cache")];
    // The unchanged assets (489 KB of xterm.js among them) are revalidated,
    // not downloaded again.
    if fresh {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, tag)], common).into_response();
    }
    (
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (header::ETAG, tag),
        ],
        common,
        body,
    )
        .into_response()
}

fn reply(status: StatusCode, mut data: Value) -> Response {
    // Tells the frontend where to sign in, instead of asking for a token.
    if status == StatusCode::UNAUTHORIZED
        && let (Some(login), Some(object)) = (oidc::login_path(), data.as_object_mut())
    {
        object.insert("login".to_owned(), json!(login));
    }
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        data.to_string(),
    )
        .into_response()
}

fn failure((status, message): Failure) -> Response {
    reply(status, json!({"error": message}))
}

async fn session(headers: HeaderMap) -> Response {
    match authorized(&headers) {
        Ok(()) => {
            let sign_out = oidc::session_user(&headers)
                .and(oidc::sign_out_url())
                .or_else(|| std::env::var("RWORKER_WEB_SIGN_OUT_URL").ok());
            reply(
                StatusCode::OK,
                json!({"data": {"signOutUrl": sign_out, "agents": crate::looks::looks().list()}}),
            )
        }
        Err(error) => failure(error),
    }
}

fn authorized(headers: &HeaderMap) -> Result<(), Failure> {
    if let Some((expected, user)) = std::env::var("RWORKER_WEB_PROXY_USER")
        .ok()
        .zip(headers.get("remote-user"))
    {
        return if user.as_bytes() == expected.as_bytes() {
            Ok(())
        } else {
            Err((
                StatusCode::FORBIDDEN,
                "This account cannot access the console.",
            ))
        };
    }
    // A console session from the built-in OpenID Connect sign-in.
    if let Some(result) = oidc::session_check(headers) {
        return result;
    }
    bearer_authorized(headers)
}

/// Page loads without credentials go to the sign-in; the API answers 401.
fn sign_in_redirect(headers: &HeaderMap, uri: &Uri) -> Option<Response> {
    if !oidc::enabled() {
        return None;
    }
    matches!(authorized(headers), Err((StatusCode::UNAUTHORIZED, _)))
        .then(|| oidc::login_redirect(&oidc::target_of(uri)))
}

fn bearer_authorized(headers: &HeaderMap) -> Result<(), Failure> {
    let Some(path) = std::env::var_os("RWORKER_WEB_TOKEN_FILE") else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Console access is unavailable.",
        ));
    };
    let expected = super::token_file::read(path.as_ref()).map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Console access is unavailable.",
        )
    })?;
    let expected = expected.trim().as_bytes();
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
        .unwrap_or_default();
    if expected.len() < 32 {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Console access is unavailable.",
        ));
    }
    if expected.len() != given.len()
        || expected
            .iter()
            .zip(given)
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            != 0
    {
        return Err((StatusCode::UNAUTHORIZED, "Enter the console access token."));
    }
    Ok(())
}

fn name(value: &str) -> Result<&str, Failure> {
    if value.len() <= 128
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        Ok(value)
    } else {
        Err(BAD_NAME)
    }
}

fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// A failed controller command, with what it reported on stderr.
#[derive(Debug)]
pub(super) struct RunFailure(StatusCode, String);

impl From<Failure> for RunFailure {
    fn from((status, message): Failure) -> Self {
        Self(status, message.to_owned())
    }
}

fn run_failure(RunFailure(status, message): RunFailure) -> Response {
    reply(status, json!({"error": message}))
}

/// The last lines a failed command wrote to stderr, secrets masked and
/// short enough for a console message.
fn command_detail(stderr: &[u8]) -> String {
    let text = crate::cmd::log_cache::redact_text(&String::from_utf8_lossy(stderr));
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut detail = lines[lines.len().saturating_sub(3)..].join(" · ");
    if detail.len() > 400 {
        let mut end = 400;
        while !detail.is_char_boundary(end) {
            end -= 1;
        }
        detail.truncate(end);
        detail.push('…');
    }
    detail
}

const COMMAND_ERROR: Failure = (
    StatusCode::BAD_GATEWAY,
    "The controller did not complete the request.",
);

async fn run(args: Vec<String>, seconds: u16) -> Result<String, RunFailure> {
    // Queue briefly: a create in flight must not turn a second tab's reads
    // into "busy" at once.
    let busy = (
        StatusCode::SERVICE_UNAVAILABLE,
        "Console is busy. Try again shortly.",
    );
    let permit = tokio::time::timeout(QUEUE_WAIT, REQUESTS.acquire())
        .await
        .map_err(|_| busy)?
        .map_err(|_| busy)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        exec(args, seconds, 5)
    })
    .await
    .map_err(|_| RunFailure::from(COMMAND_ERROR))?
}

/// Runs `rworker ARGS` under `timeout`: SIGTERM after SECONDS, SIGKILL
/// KILL_AFTER seconds later. Blocks, so call it from `spawn_blocking`.
fn exec(args: Vec<String>, seconds: u16, kill_after: u16) -> Result<String, RunFailure> {
    let command_error = COMMAND_ERROR;
    let exe = std::env::current_exe().map_err(|_| command_error)?;
    let mut command = Command::new("timeout");
    // Logs keep the colors already in them (job prefixes, compiler
    // output) for the console's viewer; everything else is plain text.
    if args.first().map(String::as_str) != Some("logs") {
        command.env("NO_COLOR", "1");
    }
    let mut child = command
        .args([
            &format!("--kill-after={kill_after}s"),
            &format!("{seconds}s"),
        ])
        .arg(exe)
        .args(args)
        .env("RWORKER_LOCAL_RELAY", "1")
        .env_remove("SSH_CONNECTION")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| command_error)?;
    let stderr = child.stderr.take().ok_or(command_error)?;
    let errors = std::thread::spawn(move || {
        let mut collected = Vec::new();
        let mut limited = stderr.take(64 * 1024);
        let _ = limited.read_to_end(&mut collected);
        // Keep draining so a chatty command never blocks on a full pipe.
        let _ = std::io::copy(&mut limited.into_inner(), &mut std::io::sink());
        collected
    });
    let mut output = Vec::new();
    let result = child
        .stdout
        .take()
        .ok_or(command_error)?
        .take(MAX_OUTPUT + 1)
        .read_to_end(&mut output);
    let status = child.wait().map_err(|_| command_error)?;
    let stderr = errors.join().unwrap_or_default();
    if output.len() as u64 > MAX_OUTPUT {
        return Err(RunFailure::from((
            StatusCode::PAYLOAD_TOO_LARGE,
            "Output exceeds the console limit.",
        )));
    }
    if result.is_err() || !status.success() {
        let detail = command_detail(&stderr);
        let message = match status.code() {
            Some(124 | 137) => format!("The controller did not answer within {seconds} s."),
            _ if !detail.is_empty() => detail,
            Some(255) => "Could not reach the worker over SSH.".to_owned(),
            Some(code) => format!("The controller did not complete the request (exit {code})."),
            None => command_error.1.to_owned(),
        };
        return Err(RunFailure(StatusCode::BAD_GATEWAY, message));
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}

async fn read(headers: HeaderMap, command: Result<(Vec<String>, bool), Failure>) -> Response {
    let result: Result<Value, RunFailure> = async {
        authorized(&headers)?;
        let (args, structured) = command?;
        let processes = args.first().is_some_and(|arg| arg == "ps");
        let output = run(args, 20).await.map_err(|error| {
            if processes && error.0 == StatusCode::BAD_GATEWAY {
                RunFailure(
                    error.0,
                    format!(
                        "Could not read job processes over SSH from the controller: {}",
                        error.1
                    ),
                )
            } else {
                error
            }
        })?;
        if structured {
            serde_json::from_str(&output).map_err(|_| {
                RunFailure::from((StatusCode::BAD_GATEWAY, "Invalid controller response."))
            })
        } else {
            Ok(Value::String(output))
        }
    }
    .await;
    match result {
        Ok(data) => reply(StatusCode::OK, json!({"data": data})),
        Err(error) => run_failure(error),
    }
}

async fn list(
    Path(view): Path<String>,
    State(dir): State<PathBuf>,
    headers: HeaderMap,
) -> Response {
    match view.as_str() {
        "workers" => return cached_workers(&headers, dir).await,
        "jobs" => return cached_jobs(&headers, None).await,
        "creates" => {
            return match authorized(&headers) {
                Ok(()) => reply(StatusCode::OK, json!({"data": creates::list()})),
                Err(error) => failure(error),
            };
        }
        _ => {}
    }
    let query = match view.as_str() {
        "events" => Ok(words(&["events", "--json"])),
        "profiles" => Ok(words(&["profiles", "--json"])),
        _ => Err(NOT_FOUND),
    };
    read(headers, query.map(|args| (args, true))).await
}

async fn cached_workers(headers: &HeaderMap, dir: PathBuf) -> Response {
    if let Err(error) = authorized(headers) {
        return failure(error);
    }
    let snapshot = tokio::task::spawn_blocking(move || {
        let cached = super::inventory_cache::read(&dir, false);
        let stale = cached.is_none();
        let data = cached
            .map(|(workers, _)| workers)
            .or_else(|| super::inventory_cache::read_last(&dir))
            .unwrap_or_else(|| json!([]));
        let ctx = crate::ctx::Ctx::from_env();
        let merged = crate::cmd::history::with_retired(&ctx, &data.to_string()).ok()?;
        let rows = serde_json::from_str::<Value>(&merged).ok()?;
        Some(json!({"data": rows, "stale": stale}))
    })
    .await;
    match snapshot {
        Ok(Some(payload)) => {
            // The console revalidates with If-None-Match, so a poll that finds
            // nothing new costs no body.
            let tag = super::inventory_api::entity_tag(&payload.to_string());
            let mut response = if super::inventory_api::not_modified(headers, &tag) {
                (
                    StatusCode::NOT_MODIFIED,
                    [(header::CACHE_CONTROL, "no-store")],
                )
                    .into_response()
            } else {
                reply(StatusCode::OK, payload)
            };
            if let Ok(value) = header::HeaderValue::from_str(&tag) {
                response.headers_mut().insert(header::ETAG, value);
            }
            response
        }
        _ => failure((StatusCode::BAD_GATEWAY, "Could not read worker history.")),
    }
}

/// Jobs of reachable workers from `rworker jobs --json`, reused for a few
/// seconds so the console's refreshes do not open a session per worker
/// every time. It covers the workers the log collector may not reach,
/// such as pool workers.
static LIVE_JOBS: std::sync::Mutex<Option<(std::time::Instant, Vec<Value>)>> =
    std::sync::Mutex::new(None);

async fn live_jobs() -> Vec<Value> {
    // The job collector's snapshot: no wait for the slowest worker.
    if let Ok(Some(rows)) = tokio::task::spawn_blocking(crate::cmd::jobs::cached_job_records).await
    {
        return rows;
    }
    let cached = LIVE_JOBS.lock().ok().and_then(|guard| guard.clone());
    if let Some((at, rows)) = &cached
        && at.elapsed() < std::time::Duration::from_secs(15)
    {
        return rows.clone();
    }
    match run(words(&["jobs", "--json"]), 30)
        .await
        .ok()
        .and_then(|output| serde_json::from_str::<Vec<Value>>(&output).ok())
    {
        Some(rows) => {
            if let Ok(mut guard) = LIVE_JOBS.lock() {
                *guard = Some((std::time::Instant::now(), rows.clone()));
            }
            rows
        }
        None => cached.map(|(_, rows)| rows).unwrap_or_default(),
    }
}

async fn cached_jobs(headers: &HeaderMap, worker: Option<String>) -> Response {
    if let Err(error) = authorized(headers) {
        return failure(error);
    }
    let filter = worker.clone();
    let snapshot = tokio::task::spawn_blocking(move || {
        let mut rows = std::collections::BTreeMap::new();
        let ctx = crate::ctx::Ctx::from_env();
        for (name, job) in crate::cmd::log_cache::archived_jobs(&ctx, worker.as_deref())? {
            let row = json!({"worker": name, "job": job, "state": "archived"});
            rows.insert((name, job), row);
        }
        if let Some(dir) = crate::event_history::directory() {
            let (states, topics) = crate::event_history::jobs(&dir)?;
            for (name, jobs) in states {
                if worker.as_ref().is_some_and(|filter| filter != &name) {
                    continue;
                }
                for (job, state) in jobs {
                    let mut row = json!({"worker": name, "job": job, "state": state});
                    if let Some(topic) = topics.get(&name).and_then(|jobs| jobs.get(&job)) {
                        row["topic"] = json!(topic);
                    }
                    rows.insert((name.clone(), job), row);
                }
            }
        }
        Ok::<_, std::io::Error>(rows)
    })
    .await;
    let Ok(Ok(mut rows)) = snapshot else {
        return failure((StatusCode::BAD_GATEWAY, "Could not read the job cache."));
    };
    for live in live_jobs().await {
        let (Some(name), Some(job)) = (live["worker"].as_str(), live["job"].as_str()) else {
            continue;
        };
        if filter.as_deref().is_some_and(|filter| filter != name) {
            continue;
        }
        rows.insert((name.to_owned(), job.to_owned()), live.clone());
    }
    reply(
        StatusCode::OK,
        json!({"data": rows.into_values().collect::<Vec<_>>()}),
    )
}

fn worker_command(
    view: &str,
    worker: &str,
    job: Option<&str>,
) -> Result<(Vec<String>, bool), Failure> {
    let worker = name(worker)?;
    if matches!(view, "logs" | "archived-logs" | "raw-logs" | "raw-archive") {
        let mut args = words(&["logs", worker, "--lines", "200"]);
        if let Some(job) = job {
            args.push(name(job)?.into());
        }
        if matches!(view, "archived-logs" | "raw-archive") {
            args.push("--cached".into());
        }
        if matches!(view, "logs" | "archived-logs") {
            args.push("--redact".into());
        }
        return Ok((args, false));
    }
    match (view, job) {
        ("inspect", None) => Ok((words(&["inspect", worker, "--json"]), true)),
        ("boot", None) => Ok((words(&["inspect", worker, "--boot", "--json"]), true)),
        ("processes", None) => Ok((words(&["ps", worker]), false)),
        ("builder", None) => Ok((words(&["setup", "nix-builder", worker]), false)),
        _ => Err(NOT_FOUND),
    }
}

async fn worker_view(Path((view, worker)): Path<(String, String)>, headers: HeaderMap) -> Response {
    if view == "creates" {
        return match authorized(&headers) {
            Ok(()) => match creates::get(&worker) {
                Some(create) => reply(StatusCode::OK, json!({"data": create})),
                None => failure((StatusCode::NOT_FOUND, "Unknown create request.")),
            },
            Err(error) => failure(error),
        };
    }
    if view == "profiles" {
        return read(
            headers,
            name(&worker).map(|profile| (words(&["profiles", profile, "--json"]), true)),
        )
        .await;
    }
    if view == "jobs" {
        return match name(&worker) {
            Ok(_) => cached_jobs(&headers, Some(worker)).await,
            Err(error) => failure(error),
        };
    }
    read(headers, worker_command(&view, &worker, None)).await
}

async fn job_view(
    Path((view, worker, job)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    read(headers, worker_command(&view, &worker, Some(&job))).await
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
enum Action {
    Create {
        profile: String,
        ttl: String,
        topic: String,
        #[serde(default)]
        flavor: Option<String>,
        #[serde(default)]
        disk: Option<u32>,
        #[serde(default)]
        scratch: bool,
        #[serde(default)]
        no_niks3_token: bool,
        #[serde(default)]
        agent_id: Option<String>,
        #[serde(default)]
        ssh_key: Option<String>,
        #[serde(default)]
        netbird_groups: Vec<String>,
        #[serde(default)]
        tailscale_tags: Vec<String>,
    },
    Extend {
        worker: String,
        ttl: String,
    },
    Topic {
        worker: String,
        topic: String,
    },
    Claim {
        worker: String,
        topic: String,
    },
    Delete {
        worker: String,
    },
    Start {
        worker: String,
        job: String,
        command: String,
        #[serde(default)]
        topic: String,
    },
    Register {
        worker: String,
        job: String,
        path: String,
        #[serde(default)]
        topic: String,
    },
    Exec {
        profile: String,
        ttl: String,
        topic: String,
        command: String,
    },
    RenewToken {
        worker: String,
    },
}

fn ttl(value: &str) -> Result<&str, Failure> {
    if !value.is_empty()
        && value.len() <= 16
        && value.as_bytes()[0].is_ascii_digit()
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || b"hm".contains(&b))
    {
        Ok(value)
    } else {
        Err(BAD_TTL)
    }
}

fn topic(value: &str) -> Result<&str, Failure> {
    if value.len() <= 255 && !value.starts_with('-') && !value.contains(['\0', '\r', '\n']) {
        Ok(value)
    } else {
        Err(BAD_TOPIC)
    }
}

/// A NetBird group name: printable, at most 128 bytes, no leading dash.
fn overlay_name(value: &str) -> Result<&str, Failure> {
    if !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && !value.chars().any(char::is_control)
    {
        Ok(value)
    } else {
        Err(BAD_GROUP)
    }
}

impl Action {
    fn command(&self) -> Result<(Vec<String>, u16), Failure> {
        let args = match self {
            Self::Create {
                profile,
                ttl: duration,
                topic: title,
                flavor,
                disk,
                scratch,
                no_niks3_token,
                agent_id,
                ssh_key,
                netbird_groups,
                tailscale_tags,
            } => {
                let ci = crate::github_profiles::from_name(profile).is_some();
                if ci
                    && (flavor.is_some()
                        || disk.is_some()
                        || *scratch
                        || *no_niks3_token
                        || agent_id.is_some()
                        || !netbird_groups.is_empty()
                        || !tailscale_tags.is_empty())
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "That profile does not accept flavor, disk, scratch, agent ID, cache token or overlay options.",
                    ));
                }
                let mut args = words(&[
                    "up",
                    "--no-nix-cache",
                    "--no-nix-auth",
                    "--profile",
                    name(profile)?,
                    "--ttl",
                    ttl(duration)?,
                    "--topic",
                    topic(title)?,
                    "--json",
                ]);
                if let Some(flavor) = flavor {
                    args.extend(words(&["--flavor", name(flavor)?]));
                }
                if let Some(disk) = disk {
                    if *disk == 0 {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            "The disk size must be at least 1 GiB.",
                        ));
                    }
                    args.extend(["--disk".into(), disk.to_string()]);
                }
                if *scratch {
                    args.push("--scratch".into());
                }
                if *no_niks3_token {
                    args.push("--no-niks3-token".into());
                }
                if let Some(id) = agent_id {
                    if id.is_empty()
                        || id.len() > 128
                        || !id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
                        || id.starts_with('-')
                    {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            "The agent ID uses letters, digits, dots, underscores, colons and dashes (at most 128, no leading dash).",
                        ));
                    }
                    args.extend(words(&["--agent-id", id]));
                }
                if let Some(keys) = ssh_key {
                    for key in keys.lines().map(str::trim).filter(|key| !key.is_empty()) {
                        if !crate::server::worker_ssh::valid_extra_public_key(key) {
                            return Err((
                                StatusCode::BAD_REQUEST,
                                "One of the SSH keys is not a valid public key.",
                            ));
                        }
                        args.extend(["--extra-ssh-key".into(), key.into()]);
                    }
                }
                // The controller checks them against the profile.
                for group in netbird_groups {
                    args.extend(words(&["--netbird-group", overlay_name(group)?]));
                }
                for tag in tailscale_tags {
                    let valid = tag
                        .strip_prefix("tag:")
                        .is_some_and(|rest| name(rest).is_ok());
                    if !valid {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            "A Tailscale tag looks like tag:name.",
                        ));
                    }
                    args.extend(words(&["--tailscale-tag", tag]));
                }
                return Ok((args, 900));
            }
            Self::Extend {
                worker,
                ttl: duration,
            } => words(&["extend", name(worker)?, "--ttl", ttl(duration)?]),
            Self::Topic {
                worker,
                topic: title,
            } => words(&["topic", name(worker)?, topic(title)?]),
            Self::Claim {
                worker,
                topic: title,
            } => words(&["claim", name(worker)?, "--topic", topic(title)?]),
            Self::Delete { worker } => words(&["down", name(worker)?]),
            Self::Start {
                worker,
                job,
                command,
                topic: title,
            } if !command.trim().is_empty() && !command.contains('\0') => words(&[
                "start",
                name(worker)?,
                "--name",
                name(job)?,
                "--topic",
                topic(title)?,
                "--",
                command,
            ]),
            Self::Register {
                worker,
                job,
                path,
                topic: title,
            } if path.starts_with('/') && !path.contains('\0') => words(&[
                "register",
                name(worker)?,
                name(job)?,
                "--log",
                path,
                "--topic",
                topic(title)?,
            ]),
            Self::Exec {
                profile,
                ttl: duration,
                topic: title,
                command,
            } if !command.trim().is_empty() && !command.contains('\0') => {
                return Ok((
                    words(&[
                        "exec",
                        "--no-nix-cache",
                        "--no-nix-auth",
                        "--profile",
                        name(profile)?,
                        "--ttl",
                        ttl(duration)?,
                        "--topic",
                        topic(title)?,
                        "--",
                        command,
                    ]),
                    3600,
                ));
            }
            Self::RenewToken { worker } => words(&["niks3-token", name(worker)?]),
            _ => return Err(BAD_REQUEST),
        };
        Ok((args, 45))
    }
}

async fn action(headers: HeaderMap, body: Bytes) -> Response {
    let result: Result<(StatusCode, Value), RunFailure> = async {
        authorized(&headers)?;
        if !same_origin(&headers) {
            return Err(RunFailure::from((
                StatusCode::FORBIDDEN,
                "Open the console on its configured hostname.",
            )));
        }
        if headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            != Some("application/json")
        {
            return Err(BAD_REQUEST.into());
        }
        let requested: Action = serde_json::from_slice(&body).map_err(|_| BAD_REQUEST)?;
        if matches!(requested, Action::Exec { .. }) {
            return Err(BAD_REQUEST.into());
        }
        let (args, seconds) = requested.command()?;
        // Creating takes minutes: answer 202 and let the console follow the
        // request under /v1/ui/creates.
        if let Action::Create {
            profile,
            ttl: duration,
            topic: title,
            ..
        } = &requested
        {
            let create = creates::submit(args, profile, duration, title)?;
            return Ok((StatusCode::ACCEPTED, json!({"create": create})));
        }
        run(args, seconds).await?;
        Ok((StatusCode::OK, Value::Null))
    }
    .await;
    match result {
        Ok((status, data)) => reply(status, json!({"ok": true, "data": data})),
        Err(error) => run_failure(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assets_are_revalidated_with_their_etag() {
        let first = asset(&HeaderMap::new(), "text/css", "body {}");
        assert_eq!(first.status(), StatusCode::OK);
        let tag = first.headers()[header::ETAG].clone();
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, tag.clone());
        let again = asset(&headers, "text/css", "body {}");
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(again.headers()[header::ETAG], tag);
        let changed = asset(&headers, "text/css", "body { margin: 0 }");
        assert_eq!(changed.status(), StatusCode::OK);
    }

    #[test]
    fn only_the_terminal_document_may_use_inline_style_elements() {
        assert!(!policy_for("/").contains("unsafe-inline"));
        assert!(!policy_for("/assets/app.js").contains("unsafe-inline"));
        assert!(policy_for("/terminal").contains("style-src-elem 'self' 'unsafe-inline'"));
        assert!(policy_for("/terminal").contains("frame-ancestors 'self'"));
        assert!(policy_for("/").contains("frame-ancestors 'none'"));
    }

    #[test]
    fn command_detail_keeps_the_last_lines_and_masks_secrets() {
        let detail = command_detail(b"starting\n\nfirst\nPASSWORD=hunter2\nssh: connect to host 100.64.0.1 port 22: Connection timed out\n");
        assert_eq!(
            detail,
            "first \u{b7} PASSWORD=[REDACTED] \u{b7} ssh: connect to host 100.64.0.1 port 22: Connection timed out"
        );
        assert!(command_detail(&b"x".repeat(1000)).ends_with('\u{2026}'));
        assert_eq!(command_detail(b"\n \n"), "");
    }

    #[test]
    fn create_validates_and_forwards_multiple_keys_for_all_profiles() {
        let first = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB first";
        let second = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgIC second";
        for profile in ["standard", "gh-aarch64"] {
            let input = json!({"action":"create", "profile":profile, "ttl":"2h", "topic":"", "ssh_key":format!("{first}\n\n{second}")});
            let args = serde_json::from_value::<Action>(input)
                .unwrap()
                .command()
                .unwrap()
                .0;
            let keys: Vec<_> = args
                .windows(2)
                .filter(|pair| pair[0] == "--extra-ssh-key")
                .map(|pair| pair[1].as_str())
                .collect();
            assert_eq!(keys, [first, second]);
            let bad = json!({"action":"create", "profile":profile, "ttl":"2h", "topic":"", "ssh_key":format!("{first}\nssh-ed25519 YWJj")});
            assert!(
                serde_json::from_value::<Action>(bad)
                    .unwrap()
                    .command()
                    .is_err()
            );
        }
    }

    #[test]
    fn create_accepts_openstack_overrides_and_keeps_controller_credentials_local() {
        let input = json!({
            "action": "create", "profile": "standard", "ttl": "2h", "topic": "test",
            "flavor": "s1.large", "disk": 250, "scratch": true,
            "no_niks3_token": true, "agent_id": "codex:fixture",
        });
        let args = serde_json::from_value::<Action>(input.clone())
            .unwrap()
            .command()
            .unwrap()
            .0;
        assert_eq!(
            args,
            [
                "up",
                "--no-nix-cache",
                "--no-nix-auth",
                "--profile",
                "standard",
                "--ttl",
                "2h",
                "--topic",
                "test",
                "--json",
                "--flavor",
                "s1.large",
                "--disk",
                "250",
                "--scratch",
                "--no-niks3-token",
                "--agent-id",
                "codex:fixture",
            ]
        );
        for (field, bad) in [
            ("profile", json!("gh-aarch64")),
            ("flavor", json!("--ssh")),
            ("disk", json!(0)),
            ("agent_id", json!("--json")),
        ] {
            let mut copy = input.clone();
            copy[field] = bad;
            assert!(
                serde_json::from_value::<Action>(copy)
                    .unwrap()
                    .command()
                    .is_err()
            );
        }
        let minimal = json!({
            "action": "create", "profile": "gh-aarch64", "ttl": "2h", "topic": "",
        });
        assert!(
            serde_json::from_value::<Action>(minimal)
                .unwrap()
                .command()
                .is_ok()
        );
    }

    #[test]
    fn create_passes_overlay_groups_and_tags_to_the_controller() {
        let input = json!({
            "action": "create", "profile": "standard", "ttl": "2h", "topic": "",
            "netbird_groups": ["package mirror"], "tailscale_tags": ["tag:staging"],
        });
        let args = serde_json::from_value::<Action>(input.clone())
            .unwrap()
            .command()
            .unwrap()
            .0;
        assert!(args.ends_with(&words(&[
            "--netbird-group",
            "package mirror",
            "--tailscale-tag",
            "tag:staging",
        ])));
        for (field, bad) in [
            ("netbird_groups", json!(["--ssh"])),
            ("netbird_groups", json!([""])),
            ("tailscale_tags", json!(["staging"])),
            ("tailscale_tags", json!(["tag:--x"])),
        ] {
            let mut copy = input.clone();
            copy[field] = bad;
            assert!(
                serde_json::from_value::<Action>(copy)
                    .unwrap()
                    .command()
                    .is_err()
            );
        }
        let ci = json!({
            "action": "create", "profile": "gh-aarch64", "ttl": "2h", "topic": "",
            "netbird_groups": ["staging"],
        });
        assert!(
            serde_json::from_value::<Action>(ci)
                .unwrap()
                .command()
                .is_err()
        );
    }

    #[test]
    fn validates_control_fields_and_preserves_job_command() {
        assert!(worker_command("logs", "../secret", None).is_err());
        assert!(
            Action::Topic {
                worker: "example".into(),
                topic: "--force".into()
            }
            .command()
            .is_err()
        );
        let action = Action::Start {
            worker: "example".into(),
            job: "build".into(),
            command: "printf 'hello world'".into(),
            topic: "greeting".into(),
        };
        assert_eq!(
            action.command().unwrap().0,
            [
                "start",
                "example",
                "--name",
                "build",
                "--topic",
                "greeting",
                "--",
                "printf 'hello world'"
            ]
        );
    }
}
