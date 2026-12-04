use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Router, routing::get};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::watch::Receiver;

use super::inventory_cache;

pub(super) fn serve(dir: PathBuf, socket: &str) -> io::Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?
        .block_on(async move {
            match std::fs::remove_file(socket) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let listener = tokio::net::UnixListener::bind(socket)?;
            std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o660))?;
            let app = Router::new()
                .route("/v1/workers", get(workers))
                .route("/v1/workers/events/ws", get(events))
                .route("/v1/workers/{name}", get(worker));
            #[cfg(feature = "web")]
            let app = super::web::routes(app);
            axum::serve(listener, app.with_state(dir)).await
        })
}

async fn events(
    State(dir): State<PathBuf>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    upgrade_inventory(dir, true, None, upgrade)
}

/// Counters that change when something a console shows changes. A console's
/// update socket turns each bump into a typed message.
pub(super) struct Signals {
    pub(super) jobs: Option<Receiver<u64>>,
    pub(super) events: Option<Receiver<u64>>,
    pub(super) creates: Option<Receiver<u64>>,
}

/// Waits for the next bump of RECEIVER; pends forever without one, and drops
/// a receiver whose sender is gone.
async fn bumped(receiver: &mut Option<Receiver<u64>>) {
    match receiver.as_mut() {
        Some(inner) => {
            if inner.changed().await.is_err() {
                *receiver = None;
            }
        }
        None => std::future::pending().await,
    }
}

/// The messages of the console's update socket, one JSON object per frame:
/// `inventory`, `jobs`, `events` and `creates` say that the console should
/// fetch that view again (the inventory with If-None-Match), `heartbeat` is
/// sent every 5 s so the console's watchdog can tell a live socket from a
/// dead one.
fn typed(kind: &str) -> String {
    json!({"type": kind}).to_string()
}

/// With SIGNALS, sends typed messages for the console. Without, SEND_SNAPSHOT
/// picks between full inventory lines (automation clients) and nothing.
pub(super) fn upgrade_inventory(
    dir: PathBuf,
    send_snapshot: bool,
    signals: Option<Signals>,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade
        .max_message_size(125)
        .max_frame_size(125)
        .on_upgrade(move |socket| stream_inventory(dir, send_snapshot, signals, socket))
}

pub(super) async fn stream_inventory(
    dir: PathBuf,
    send_snapshot: bool,
    signals: Option<Signals>,
    mut socket: WebSocket,
) {
    let console = signals.is_some();
    let mut signals = signals.unwrap_or(Signals {
        jobs: None,
        events: None,
        creates: None,
    });
    let mut source = inventory_cache::Events::new(dir);
    let mut ticks = tokio::time::interval(Duration::from_millis(250));
    // A blank line every 5 s doubles as the heartbeat of the JSON-lines
    // clients: they skip it. The console gets a typed heartbeat instead.
    let mut heartbeats = tokio::time::interval(Duration::from_secs(5));
    // Jobs of workers the log collector cannot reach (pools) raise no
    // signal, so the console is told to look again every minute.
    let mut catch_up = tokio::time::interval(Duration::from_secs(60));
    catch_up.reset();
    loop {
        let text = tokio::select! {
            _ = ticks.tick() => {
                let Ok((next, result)) = tokio::task::spawn_blocking(move || {
                    let update = source.next_snapshot().map(|snapshot| snapshot.map(|body| {
                        if send_snapshot { format!("{body}\n") } else { typed("inventory") }
                    }));
                    (source, update)
                }).await else { return };
                source = next;
                match result {
                    Ok(Some(text)) if send_snapshot || console => text,
                    Ok(_) => continue,
                    Err(_) => return,
                }
            }
            _ = heartbeats.tick() => if console { typed("heartbeat") } else { "\n".into() },
            _ = catch_up.tick(), if console => typed("jobs"),
            () = bumped(&mut signals.jobs) => typed("jobs"),
            () = bumped(&mut signals.events) => typed("events"),
            () = bumped(&mut signals.creates) => typed("creates"),
            message = socket.recv() => {
                match message {
                    // A console sends its token even when the proxy already
                    // authenticated it.
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Text(_))) => continue,
                    _ => return,
                }
            }
        };
        if !matches!(
            tokio::time::timeout(
                Duration::from_secs(3),
                socket.send(Message::Text(text.into()))
            )
            .await,
            Ok(Ok(()))
        ) {
            return;
        }
    }
}

async fn workers(State(dir): State<PathBuf>, headers: HeaderMap) -> Response {
    inventory(dir, headers, None).await
}

async fn worker(
    State(dir): State<PathBuf>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    inventory(dir, headers, Some(name)).await
}

async fn inventory(dir: PathBuf, headers: HeaderMap, name: Option<String>) -> Response {
    let Ok(Some((mut workers, age))) =
        tokio::task::spawn_blocking(move || inventory_cache::read(&dir, false)).await
    else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "inventory unavailable");
    };
    if let Some(name) = name {
        let Some(worker) = workers.as_array_mut().and_then(|items| {
            items
                .iter_mut()
                .find(|worker| worker["name"].as_str() == Some(&name))
        }) else {
            return error(StatusCode::NOT_FOUND, "worker not found");
        };
        workers = worker.take();
    }
    let body = workers.to_string();
    let tag = entity_tag(&body);
    let unchanged = not_modified(&headers, &tag);
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, "application/json")], body).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(
        header::ETAG,
        header::HeaderValue::from_str(&tag).expect("hex ETag"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-cache"),
    );
    headers.insert(
        "x-rworker-inventory-age-ms",
        header::HeaderValue::from_str(&age.as_millis().to_string()).expect("decimal age"),
    );
    response
}

/// A weak ETag for BODY, shared by every endpoint that revalidates.
pub(super) fn entity_tag(body: &str) -> String {
    let mut hash = DefaultHasher::new();
    body.hash(&mut hash);
    format!("W/\"{:016x}\"", hash.finish())
}

/// Whether the request's If-None-Match already names TAG.
pub(super) fn not_modified(headers: &HeaderMap, tag: &str) -> bool {
    headers.get_all(header::IF_NONE_MATCH).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value.split(',').map(str::trim).any(|candidate| {
                candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == &tag[2..]
            })
        })
    })
}

fn error(status: StatusCode, message: &str) -> Response {
    let body: Value = json!({"error": message});
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body.to_string(),
    )
        .into_response()
}
