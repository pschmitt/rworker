//! The TUI's state and keys. The worker list is the base view; jobs and
//! text views (logs, events, inspect, ps, command output) stack on it and
//! Esc goes back.

use super::create::{self, After, CreateWorker};
use super::proc::{self, Msg, Stream};
use super::{Start, View};
use crate::ctx::Ctx;
use crate::jq::{self, get};
use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture, Event};
use ratatui::crossterm::execute;
use ratatui::layout::{Direction, Rect};
use ratatui::widgets::TableState;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

#[cfg(test)]
mod key_tests;
mod keys;
mod messages;
mod mouse;
mod prompt;

pub use prompt::split_words;

use messages::gone_jobs;
#[cfg(test)]
use messages::note_lifecycle;

struct MouseCapture;

impl Drop for MouseCapture {
    fn drop(&mut self) {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
}

/// Lines kept per text view.
const MAX_LINES: usize = 20_000;

pub struct Worker {
    pub name: String,
    pub kind: String,
    pub profile: String,
    pub status: String,
    pub owner: String,
    pub agent: String,
    agent_id: String,
    pub topic: String,
    pub ips: String,
    pub created: Option<i64>,
    pub mine: bool,
    pub retired: bool,
    /// Nerd Font glyph of the worker's image (or its kind's fallback).
    pub glyph: String,
    raw: Value,
}

/// How soon a worker goes away, for the EXPIRES color.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    None,
    Soon,
    Now,
    Idle,
}

impl Worker {
    fn from(v: &Value, owner: &str) -> Worker {
        let s = |k: &str| jq::or_empty(get(v, k));
        let owner_v = s("owner");
        let kind = s("kind");
        Worker {
            name: s("name"),
            profile: match s("profile") {
                p if p.is_empty() => "standard".into(),
                p => p,
            },
            status: s("status").to_ascii_uppercase(),
            mine: kind == "adhoc" && owner_v == owner,
            kind,
            owner: owner_v,
            agent: s("agent"),
            agent_id: s("agent_id"),
            topic: s("topic"),
            ips: jq::or_empty(&crate::table::ips_label(v)),
            created: get(v, "created_at")
                .as_str()
                .and_then(crate::time::created_epoch),
            retired: false,
            glyph: crate::pool_icon::glyph(v).to_owned(),
            raw: v.clone(),
        }
    }

    /// EXPIRES of `ls`: the time left, the grace period, or a pool
    /// worker's state.
    pub fn expiry(&self, now: f64) -> (String, Urgency) {
        let w = &self.raw;
        let pool_state = get(w, "pool_state");
        if crate::table::is_pool(w) && jq::truthy(pool_state) {
            let last_busy = get(w, "last_busy");
            if pool_state.as_str() == Some("idle") && jq::truthy(last_busy) {
                let idle = crate::table::dur(now - jq::as_f64(last_busy));
                (format!("idle {idle}"), Urgency::Idle)
            } else {
                (jq::raw(pool_state), Urgency::None)
            }
        } else if jq::gt_num(get(w, "grace_until"), now) {
            let left = jq::as_f64(get(w, "grace_until")) - now;
            (format!("grace {}", crate::table::dur(left)), Urgency::Now)
        } else if jq::gt_num(get(w, "expires_at"), 0.0) {
            let left = jq::as_f64(get(w, "expires_at")) - now;
            let u = if left < 0.0 {
                Urgency::Now
            } else if left < 900.0 {
                Urgency::Soon
            } else {
                Urgency::None
            };
            (crate::table::dur(left), u)
        } else {
            ("-".into(), Urgency::None)
        }
    }

    pub fn age(&self, now: f64) -> String {
        self.created
            .map_or("-".into(), |c| crate::table::dur(now - c as f64))
    }

    fn matches(&self, needle: &str) -> bool {
        needle.is_empty()
            || [
                &self.name,
                &self.kind,
                &self.status,
                &self.owner,
                &self.agent,
                &self.agent_id,
                &self.topic,
                &self.profile,
            ]
            .iter()
            .any(|f| f.to_lowercase().contains(needle))
    }
}

pub struct Jobs {
    pub worker: Option<String>,
    pub open_single: bool,
    pub show_finished: bool,
    /// Worker, job, state, start time and topic.
    pub rows: Vec<[String; 5]>,
    pub state: TableState,
    pub loading: Option<u64>,
    pub error: Option<String>,
}

pub struct Profiles {
    pub rows: Vec<Value>,
    pub state: TableState,
    request: u64,
    pub error: Option<String>,
}

pub struct TextView {
    pub title: String,
    pub worker: Option<String>,
    pub id: u64,
    pub lines: VecDeque<(String, bool)>,
    pub stream: Option<Stream>,
    /// How the process ended, once it has.
    pub exit: Option<Option<i32>>,
    pub follow: bool,
    pub top: usize,
    pub wrap: bool,
    pub filter: String,
    pub no_jobs: bool,
    jobs_loading: bool,
    /// Rows of the last draw, for paging.
    pub height: usize,
    /// The `WORKER/` (or `WORKER/JOB `) prefix of job log lines, which
    /// says nothing in a view of one worker (or job): pattern and
    /// replacement.
    pub(super) trim: Option<(regex::Regex, &'static str)>,
    seeded: bool,
    has_live_output: bool,
    /// Lines dropped from the front so far: line `i` of `lines` is number
    /// `dropped + i` overall.
    pub(super) dropped: u64,
    /// Bumped when the lines change other than by appending or dropping the
    /// oldest, which invalidates the filter cache.
    pub(super) epoch: u64,
    pub(super) matches: FilterCache,
}

/// The lines matching the filter, by overall line number, kept between
/// frames and extended as lines arrive.
#[derive(Default)]
pub(super) struct FilterCache {
    pub(super) key: Option<(u64, String, bool)>,
    /// Overall number of lines looked at.
    pub(super) seen: u64,
    pub(super) numbers: VecDeque<u64>,
}

impl TextView {
    fn push_line(&mut self, text: String, err: bool) {
        self.lines.push_back((text, err));
        if self.lines.len() > MAX_LINES {
            self.lines.pop_front();
            self.dropped += 1;
            self.top = self.top.saturating_sub(1);
        }
    }

    fn clear_lines(&mut self) {
        self.lines.clear();
        self.epoch += 1;
    }

    fn scroll(&mut self, delta: isize) {
        if delta < 0 {
            self.follow = false;
        }
        self.top = self.top.saturating_add_signed(delta);
    }
}

pub enum Sub {
    Jobs(Jobs),
    Profiles(Profiles),
    Text(TextView),
}

#[derive(Clone)]
pub enum PromptKind {
    Filter,
    TextFilter,
    Extend(String),
    Topic(String),
    Claim(String),
    Start(String),
    StartTopic(String, String),
    Command,
}

pub struct Prompt {
    pub kind: PromptKind,
    pub title: String,
    pub input: String,
    /// Cursor position in characters.
    pub cursor: usize,
    pub hint: String,
}

pub struct Confirm {
    pub text: String,
    pub args: Vec<String>,
    pub label: String,
}

/// What a background action is for.
enum Pending {
    Status {
        label: String,
        deleting: Option<String>,
    },
    JobList,
    ProfileList,
    History,
    Profiles,
    ProvisionSsh {
        remove: bool,
        stage: String,
        started: Instant,
    },
    LogPreview(u64),
    PreviewJobs(u64),
}

pub struct Flash {
    pub text: String,
    pub error: bool,
    at: Instant,
}

pub(super) struct LogDivider {
    pub area: Rect,
    pub border: Rect,
    pub direction: Direction,
}

/// How close two clicks on a row must be to count as a double-click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

pub struct App {
    pub control_host: String,
    pub owner: String,
    pub icons: bool,
    pub workers: Vec<Worker>,
    /// Workers that were deleted while the TUI ran.
    gone: Vec<String>,
    pub show_history: bool,
    history: Vec<Worker>,
    history_loading: bool,
    pub table: TableState,
    pub mouse_table: Option<Rect>,
    /// View depth, row and time of the last click on a table row.
    last_click: Option<(usize, usize, Instant)>,
    pub(super) mouse_profile_create: Option<Rect>,
    pub mouse_text: Option<Rect>,
    pub(super) log_divider: Option<LogDivider>,
    pub(super) log_drag: Option<Direction>,
    pub(super) log_width: Option<u16>,
    pub(super) log_height: Option<u16>,
    pub preview: Option<(String, TextView)>,
    /// The live preview's command and when to start it again after it ended
    /// (for example while the worker has no IP yet).
    preview_args: Vec<String>,
    preview_retry: Option<Instant>,
    pub filter: String,
    pub mine_only: bool,
    pub refreshing: bool,
    pub inventory_live: bool,
    pub refreshed: Option<(Instant, Duration)>,
    pub stale: bool,
    pub refresh_error: Option<String>,
    pub stack: Vec<Sub>,
    pub prompt: Option<Prompt>,
    pub(super) create_worker: Option<CreateWorker>,
    pub confirm: Option<Confirm>,
    pub help: bool,
    pub(super) help_top: u16,
    pub plain: bool,
    /// Started as `rworker logs`: the chrome comes on once the user leaves
    /// that log.
    logs_start: bool,
    pub flash: Option<Flash>,
    pub tick: u64,
    pending: HashMap<u64, Pending>,
    next_id: u64,
    tx: Sender<Msg>,
    refresh: Sender<()>,
    suspend: Option<Vec<String>>,
    ready_ssh: Option<Vec<String>>,
    quit: bool,
}

impl App {
    pub(super) fn new(
        control_host: String,
        owner: String,
        icons: bool,
        tx: Sender<Msg>,
        refresh: Sender<()>,
    ) -> App {
        App {
            control_host,
            owner,
            icons,
            workers: Vec::new(),
            gone: Vec::new(),
            show_history: false,
            history: Vec::new(),
            history_loading: false,
            table: TableState::default(),
            mouse_table: None,
            last_click: None,
            mouse_profile_create: None,
            mouse_text: None,
            log_divider: None,
            log_drag: None,
            log_width: None,
            log_height: None,
            preview: None,
            preview_args: Vec::new(),
            preview_retry: None,
            filter: String::new(),
            mine_only: false,
            refreshing: false,
            inventory_live: false,
            refreshed: None,
            stale: false,
            refresh_error: None,
            stack: Vec::new(),
            prompt: None,
            create_worker: None,
            confirm: None,
            help: false,
            help_top: 0,
            plain: false,
            logs_start: false,
            flash: None,
            tick: 0,
            pending: HashMap::new(),
            next_id: 0,
            tx,
            refresh,
            suspend: None,
            ready_ssh: None,
            quit: false,
        }
    }

    /// The workers shown, after the filter, sorted like `ls`.
    pub fn visible(&self) -> Vec<&Worker> {
        let needle = self.filter.to_lowercase();
        let live = self.show_history.then(|| {
            self.workers
                .iter()
                .map(|w| &w.name)
                .collect::<std::collections::HashSet<_>>()
        });
        self.workers
            .iter()
            .chain(self.history.iter().filter(|worker| {
                live.as_ref()
                    .is_some_and(|live| !live.contains(&worker.name))
            }))
            .filter(|w| (!self.mine_only || w.mine) && w.matches(&needle))
            .collect()
    }

    pub fn selected(&self) -> Option<&Worker> {
        self.visible().get(self.table.selected()?).copied()
    }

    pub fn pending_actions(&self) -> usize {
        self.pending
            .values()
            .filter(|p| matches!(p, Pending::Status { .. }))
            .count()
    }

    pub(super) fn provisioning_ssh(&self) -> Option<(&str, Duration)> {
        self.pending.values().find_map(|action| match action {
            Pending::ProvisionSsh { stage, started, .. } => {
                Some((stage.as_str(), started.elapsed()))
            }
            _ => None,
        })
    }

    pub fn flash_live(&self) -> Option<&Flash> {
        self.flash
            .as_ref()
            .filter(|f| f.at.elapsed() < Duration::from_secs(if f.error { 15 } else { 6 }))
    }

    fn say(&mut self, text: impl Into<String>, error: bool) {
        self.flash = Some(Flash {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn set_workers(&mut self, list: &[Value]) {
        let keep = self.selected().map(|w| w.name.clone());
        let mut workers: Vec<Worker> = list.iter().map(|v| Worker::from(v, &self.owner)).collect();
        workers.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
        self.workers = workers;
        self.reselect(keep);
    }

    /// Keep the selection on the same worker when the list changes.
    fn reselect(&mut self, name: Option<String>) {
        let visible = self.visible();
        let idx = name
            .and_then(|n| visible.iter().position(|w| w.name == n))
            .or_else(|| {
                (!visible.is_empty())
                    .then(|| self.table.selected().unwrap_or(0).min(visible.len() - 1))
            });
        self.table.select(idx);
    }

    /// Run `rworker ARGS` in the background; LABEL is shown when it ends.
    fn act(&mut self, args: Vec<String>, label: impl Into<String>) {
        let label = label.into();
        let id = self.id();
        self.say(format!("{label}…"), false);
        let deleting = if args.first().is_some_and(|arg| arg == "down") {
            args.get(1).cloned()
        } else {
            None
        };
        self.pending.insert(id, Pending::Status { label, deleting });
        proc::action(id, args, self.tx.clone());
    }

    pub(super) fn worker_status<'a>(&self, worker: &'a Worker) -> &'a str {
        if !worker.retired
            && !matches!(worker.status.as_str(), "DELETING" | "DELETED")
            && self.pending.values().any(|action| {
                matches!(action, Pending::Status { deleting: Some(name), .. } if name == &worker.name)
            })
        {
            "DOWN…"
        } else {
            &worker.status
        }
    }

    /// Open a text view on the output of `rworker ARGS`.
    fn open_text(&mut self, title: impl Into<String>, args: Vec<String>) {
        let view = self.text_stream(title, args);
        self.stack.push(Sub::Text(view));
    }

    fn text_stream(&mut self, title: impl Into<String>, args: Vec<String>) -> TextView {
        let id = self.id();
        let mut view = TextView {
            title: title.into(),
            worker: (args.first().is_some_and(|arg| arg == "logs"))
                .then(|| args.get(1).filter(|arg| !arg.starts_with('-')).cloned())
                .flatten(),
            id,
            lines: VecDeque::new(),
            stream: None,
            exit: None,
            follow: true,
            top: 0,
            wrap: false,
            filter: String::new(),
            no_jobs: false,
            jobs_loading: false,
            height: 20,
            trim: log_prefix(&args),
            seeded: false,
            has_live_output: false,
            dropped: 0,
            epoch: 0,
            matches: FilterCache::default(),
        };
        match Stream::spawn(id, &args, &self.tx) {
            Ok(s) => view.stream = Some(s),
            Err(e) => {
                view.push_line(format!("could not start: {e}"), true);
                view.exit = Some(None);
            }
        }
        view
    }

    fn open_view(&mut self, view: View) {
        match view {
            View::Workers => {}
            View::Jobs => self.open_jobs(None),
            View::Profiles => {
                let id = self.id();
                self.stack.push(Sub::Profiles(Profiles {
                    rows: Vec::new(),
                    state: TableState::default(),
                    request: id,
                    error: None,
                }));
                self.pending.insert(id, Pending::ProfileList);
                proc::action(id, s(&["profiles", "--json"]), self.tx.clone());
            }
            View::Events => self.open_text("events", s(&["events", "--watch"])),
            View::Logs => self.open_text("logs · all workers", s(&["logs", "--follow"])),
        }
    }

    /// `rworker logs ARGS`: the same output, chrome-less. The worker (and
    /// job) go first so the view knows whose log it is.
    fn open_logs(&mut self, args: &[String]) {
        let (positional, options) = split_log_args(args);
        let title = match positional.as_slice() {
            [] => "logs · all workers".to_owned(),
            names => format!("logs · {}", names.join("/")),
        };
        let words = std::iter::once("logs".to_owned())
            .chain(positional)
            .chain(options)
            .chain(std::iter::once("--plain".to_owned()))
            .collect();
        self.plain = true;
        self.logs_start = true;
        let mut view = self.text_stream(title, words);
        // Like the plain stream in a terminal, which wraps long lines.
        view.wrap = true;
        self.stack.push(Sub::Text(view));
    }

    /// Back to the worker list, with the chrome on after `rworker logs -f`.
    fn show_workers(&mut self) {
        self.stack.clear();
        if self.logs_start {
            self.logs_start = false;
            self.plain = false;
        }
    }

    fn open_jobs(&mut self, worker: Option<String>) {
        // One worker's list shows its whole history; the list of all workers
        // only what is active.
        let show_finished = worker.is_some();
        self.stack.push(Sub::Jobs(Jobs {
            worker,
            open_single: false,
            show_finished,
            rows: Vec::new(),
            state: TableState::default(),
            loading: None,
            error: None,
        }));
        self.reload_jobs();
    }

    fn toggle_history(&mut self) {
        let keep = self.selected().map(|w| w.name.clone());
        self.show_history = !self.show_history;
        self.reselect(keep);
        if self.show_history {
            self.load_history();
        }
    }

    fn load_history(&mut self) {
        if self.history_loading {
            return;
        }
        self.history_loading = true;
        let id = self.id();
        self.pending.insert(id, Pending::History);
        proc::action(id, s(&["__worker-history"]), self.tx.clone());
    }

    fn reload_jobs(&mut self) {
        let id = self.id();
        if let Some(Sub::Jobs(j)) = self.stack.last_mut()
            && j.loading.is_none()
        {
            // `rworker jobs` only fails for a worker that is gone.
            if let Some(name) = j
                .worker
                .as_deref()
                .and_then(|worker| deleted(&self.gone, &self.workers, worker))
            {
                j.error = Some(gone_jobs(name));
                j.rows.clear();
                return;
            }
            j.loading = Some(id);
            let args = std::iter::once("jobs".to_owned())
                .chain(j.worker.clone())
                .collect();
            self.pending.insert(id, Pending::JobList);
            proc::action(id, args, self.tx.clone());
        }
    }

    fn ask(&mut self, kind: PromptKind, title: &str, input: &str, hint: &str) {
        self.prompt = Some(Prompt {
            kind,
            title: title.into(),
            cursor: input.chars().count(),
            input: input.into(),
            hint: hint.into(),
        });
    }

    fn sync_preview(&mut self) {
        let selected = if self.stack.is_empty() && self.mouse_text.is_some() {
            self.selected()
                .map(|worker| (worker.name.as_str(), worker.retired))
        } else {
            None
        };
        if self
            .preview
            .as_ref()
            .map(|(worker, view)| (worker.as_str(), view.title.starts_with("cached logs")))
            == selected
        {
            self.retry_preview();
            return;
        }
        let selected = selected.map(|(name, retired)| (name.to_owned(), retired));
        self.preview_retry = None;
        self.preview = None;
        if let Some((worker, retired)) = selected {
            let args = if retired {
                s(&["logs", &worker, "--cached", "--lines", "100"])
            } else {
                s(&["logs", &worker, "--follow", "--quiet", "--lines", "100"])
            };
            let label = if retired { "cached logs" } else { "logs" };
            self.preview_args = if retired { Vec::new() } else { args.clone() };
            let mut view = self.text_stream(format!("{label} · {worker}"), args);
            view.wrap = true;
            if !retired && std::env::var_os("RWORKER_LOG_CACHE_READ").is_some() {
                let id = self.id();
                self.pending.insert(id, Pending::LogPreview(view.id));
                proc::action(
                    id,
                    vec!["__cached-preview".into(), worker.clone()],
                    self.tx.clone(),
                );
            }
            self.preview = Some((worker, view));
            if !retired {
                self.refresh_preview_jobs();
            }
        }
    }

    /// Start the live preview again when its stream ended, for example
    /// because the worker had no IP yet: every few seconds, until it runs.
    fn retry_preview(&mut self) {
        let Some((worker, view)) = &mut self.preview else {
            return;
        };
        if self.preview_args.is_empty()
            || view.stream.is_some()
            || view.exit.is_none()
            || self.gone.contains(worker)
        {
            self.preview_retry = None;
            return;
        }
        let due = *self
            .preview_retry
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(5));
        if Instant::now() < due {
            return;
        }
        self.preview_retry = None;
        if !view.has_live_output {
            view.clear_lines();
            view.push_line(format!("waiting for {worker}; retrying…"), true);
        }
        view.exit = None;
        match Stream::spawn(view.id, &self.preview_args, &self.tx) {
            Ok(stream) => view.stream = Some(stream),
            Err(_) => view.exit = Some(None),
        }
    }

    fn refresh_preview_jobs(&mut self) {
        let Some((worker, view)) = &mut self.preview else {
            return;
        };
        if view.jobs_loading || view.title.starts_with("cached logs") {
            return;
        }
        view.jobs_loading = true;
        let worker = worker.clone();
        let view_id = view.id;
        let id = self.id();
        self.pending.insert(id, Pending::PreviewJobs(view_id));
        proc::action(id, vec!["jobs".into(), worker], self.tx.clone());
    }

    fn text_view(&mut self, id: u64) -> Option<&mut TextView> {
        self.stack
            .iter_mut()
            .filter_map(|sub| match sub {
                Sub::Text(view) => Some(view),
                Sub::Jobs(_) | Sub::Profiles(_) => None,
            })
            .chain(self.preview.as_mut().map(|(_, view)| view))
            .find(|view| view.id == id)
    }
}

/// The prefix trim for `logs WORKER [JOB] ...`.
fn log_prefix(args: &[String]) -> Option<(regex::Regex, &'static str)> {
    let positional: Vec<&String> = args
        .iter()
        .skip(1)
        .take_while(|a| !a.starts_with('-'))
        .collect();
    if args.first().map(String::as_str) != Some("logs") {
        return None;
    }
    let (pattern, rep) = match positional.as_slice() {
        [w] => (format!(r"^(\x1b\[[0-9;]*m){}/", regex::escape(w)), "$1"),
        [w, j] => (
            format!(
                r"^\x1b\[[0-9;]*m{}/{}\x1b\[0m ",
                regex::escape(w),
                regex::escape(j)
            ),
            "",
        ),
        _ => return None,
    };
    regex::Regex::new(&pattern).ok().map(|re| (re, rep))
}

/// `logs` arguments split into WORKER [JOB] and the options (with their
/// values), in order.
fn split_log_args(args: &[String]) -> (Vec<String>, Vec<String>) {
    let valued: Vec<&str> = crate::help::flags("logs")
        .filter_map(|(name, takes_value)| takes_value.then_some(name))
        .collect();
    let (mut positional, mut options) = (Vec::new(), Vec::new());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--plain" {
            continue;
        }
        if arg.starts_with('-') {
            options.push(arg.clone());
            if valued.contains(&arg.as_str()) {
                options.extend(rest.next().cloned());
            }
        } else {
            positional.push(arg.clone());
        }
    }
    (positional, options)
}

fn s(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_string()).collect()
}

/// Put TEXT on the clipboard of the terminal (OSC 52).
fn copy(text: &str) {
    use std::io::Write;
    let enc = crate::cmd::simple::base64(text.as_bytes());
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]52;c;{enc}\x07");
    let _ = out.flush();
}

/// The cached worker list of the completions, for the first frame.
fn cached(ctx: &Ctx) -> Option<Vec<Value>> {
    let text = std::fs::read_to_string(ctx.ls_cache()).ok()?;
    match serde_json::from_str(&text).ok()? {
        Value::Array(a) => Some(a),
        _ => None,
    }
}

pub(super) fn run(ctx: &Ctx, interval: Duration, start: Start) -> std::io::Result<()> {
    let (tx, rx): (Sender<Msg>, Receiver<Msg>) = mpsc::channel();
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let paused = Arc::new(AtomicBool::new(false));
    let parked = Arc::new(AtomicBool::new(false));
    let mut app = App::new(
        ctx.control_host.clone(),
        ctx.owner(),
        ctx.icons.get(),
        tx.clone(),
        refresh_tx,
    );
    if let Some(list) = cached(ctx) {
        app.set_workers(&list);
        app.stale = true;
    }
    proc::refresher(tx.clone(), interval, refresh_rx);
    let mut exit_lines = 0;
    match start {
        Start::View(view) => app.open_view(view),
        Start::Logs {
            args,
            exit_lines: count,
        } => {
            exit_lines = count;
            app.open_logs(&args);
        }
    }
    proc::input(tx, paused.clone(), parked.clone());

    // A closed terminal or a kill ends the TUI cleanly, stopping its
    // streams; SIGINT (from an ssh session sharing the terminal) does not.
    let stop = Arc::new(AtomicBool::new(false));
    let interrupt = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGHUP, signal_hook::consts::SIGTERM] {
        let _ = signal_hook::flag::register(sig, Arc::clone(&stop));
    }
    let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupt));

    let mut term = ratatui::init();
    let mouse = MouseCapture;
    let result = (|| -> std::io::Result<()> {
        execute!(std::io::stdout(), EnableMouseCapture)?;
        let mut last_jobs_refresh = Instant::now();
        let jobs_changed = crate::cmd::events::job_signal();
        loop {
            if jobs_changed.swap(false, Ordering::SeqCst) || last_jobs_refresh.elapsed() >= interval
            {
                if matches!(app.stack.last(), Some(Sub::Jobs(_))) {
                    app.reload_jobs();
                } else if app.stack.is_empty() {
                    app.refresh_preview_jobs();
                }
                last_jobs_refresh = Instant::now();
            }
            term.draw(|f| app.draw(f))?;
            app.sync_preview();
            let mut resized = false;
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(msg) => {
                    resized = matches!(&msg, Msg::Input(Event::Resize(..)));
                    app.handle(msg);
                    // Take everything that is queued before drawing again.
                    let t0 = Instant::now();
                    while t0.elapsed() < Duration::from_millis(30) {
                        match rx.try_recv() {
                            Ok(msg) => {
                                resized |= matches!(&msg, Msg::Input(Event::Resize(..)));
                                app.handle(msg);
                            }
                            Err(_) => break,
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if resized {
                // A tmux client switch can leave cells from the old frame.
                term.autoresize()?;
                term.clear()?;
            }
            app.tick = app.tick.wrapping_add(1);
            interrupt.store(false, Ordering::SeqCst);
            if app.quit || stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            if let Some(args) = app.suspend.take().or_else(|| app.ready_ssh.take()) {
                paused.store(true, Ordering::SeqCst);
                let t0 = Instant::now();
                while !parked.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(1) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                execute!(std::io::stdout(), DisableMouseCapture)?;
                ratatui::restore();
                execute!(std::io::stdout(), Show)?;
                let status = proc::interactive(&args);
                if !matches!(status, Ok(Some(0))) {
                    use std::io::Write;
                    let mut out = std::io::stdout();
                    let _ = write!(
                        out,
                        "\n[rworker {} ended: {}] press Enter to return ",
                        if args.first().is_some_and(|arg| arg == "__connect-created") {
                            format!("ssh {}", args[1])
                        } else {
                            args.join(" ")
                        },
                        match &status {
                            Ok(Some(c)) => format!("exit {c}"),
                            Ok(None) => "killed".into(),
                            Err(e) => e.to_string(),
                        }
                    );
                    let _ = out.flush();
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                }
                term = ratatui::init();
                execute!(std::io::stdout(), EnableMouseCapture)?;
                term.clear()?;
                paused.store(false, Ordering::SeqCst);
                let _ = app.refresh.send(());
            }
        }
    })();
    // `rworker logs -f` quit from its log: the end of it stays in the
    // terminal, not the hours of output a long follow collects.
    let leftover = match (app.logs_start, app.stack.first_mut()) {
        (true, Some(Sub::Text(view))) => {
            Some(last_lines(std::mem::take(&mut view.lines), exit_lines))
        }
        _ => None,
    };
    drop(mouse);
    ratatui::restore();
    let _ = execute!(std::io::stdout(), Show);
    app.preview = None;
    // Stop the streams before the process ends.
    app.stack.clear();
    if let Some(lines) = leftover {
        print_lines(lines);
    }
    result
}

/// The last COUNT of LINES.
fn last_lines(mut lines: VecDeque<(String, bool)>, count: usize) -> VecDeque<(String, bool)> {
    lines.drain(..lines.len().saturating_sub(count));
    lines
}

/// Output lines to stdout and status lines to stderr, in order.
fn print_lines(lines: VecDeque<(String, bool)>) {
    use std::io::Write;
    let (mut out, mut err) = (std::io::stdout().lock(), std::io::stderr().lock());
    for (line, status) in lines {
        let _ = if status {
            out.flush().and_then(|()| writeln!(err, "{line}"))
        } else {
            err.flush().and_then(|()| writeln!(out, "{line}"))
        };
    }
    let _ = out.flush();
}

/// Whether a view's worker (a name, or the prefix or part of one that
/// `rworker logs` accepts) is the worker NAME.
fn refers(worker: &str, name: &str) -> bool {
    !worker.is_empty() && name.contains(worker)
}

/// The deleted worker WORKER stands for, unless a live worker matches it.
fn deleted<'a>(gone: &'a [String], live: &[Worker], worker: &str) -> Option<&'a str> {
    if live.iter().any(|w| refers(worker, &w.name)) {
        return None;
    }
    gone.iter()
        .find(|name| refers(worker, name))
        .map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(name: &str, status: &str) -> Worker {
        Worker::from(&serde_json::json!({"name": name, "status": status}), "me")
    }

    pub(super) fn log_view(worker: &str) -> TextView {
        TextView {
            title: format!("logs · {worker}"),
            worker: Some(worker.into()),
            id: 1,
            lines: VecDeque::new(),
            stream: None,
            exit: None,
            follow: true,
            top: 0,
            wrap: false,
            filter: String::new(),
            no_jobs: false,
            jobs_loading: false,
            height: 20,
            trim: None,
            seeded: false,
            has_live_output: false,
            dropped: 0,
            epoch: 0,
            matches: FilterCache::default(),
        }
    }

    #[test]
    fn quitting_a_log_leaves_only_its_last_lines() {
        let lines = |n: usize| -> VecDeque<(String, bool)> {
            (0..n).map(|i| (i.to_string(), false)).collect()
        };
        assert_eq!(last_lines(lines(3), 10), lines(3));
        let kept = last_lines(lines(15), 10);
        assert_eq!(kept.len(), 10);
        assert_eq!(kept[0].0, "5");
        assert!(last_lines(lines(3), 0).is_empty());
    }

    #[test]
    fn filter_cache_follows_appended_dropped_and_cleared_lines() {
        let numbers = |v: &TextView| -> Vec<u64> { v.matches.numbers.iter().copied().collect() };
        let mut v = log_view("w");
        for text in ["a one", "b", "c one"] {
            v.push_line(text.into(), false);
        }
        super::super::ui::refresh_matches(&mut v, "one", true);
        assert_eq!(numbers(&v), [0, 2]);
        v.push_line("d one".into(), false);
        super::super::ui::refresh_matches(&mut v, "one", true);
        assert_eq!(numbers(&v), [0, 2, 3]);
        v.lines.pop_front();
        v.dropped += 1;
        v.push_line("e".into(), false);
        super::super::ui::refresh_matches(&mut v, "one", true);
        assert_eq!(numbers(&v), [2, 3]);
        super::super::ui::refresh_matches(&mut v, "e", true);
        assert_eq!(numbers(&v), [2, 3, 4]);
        v.clear_lines();
        v.push_line("x one".into(), false);
        super::super::ui::refresh_matches(&mut v, "e", true);
        assert_eq!(numbers(&v), [1]);
    }

    #[test]
    fn views_of_a_deleted_worker_are_noted() {
        let mut stack = vec![
            Sub::Jobs(Jobs {
                worker: Some("adhoc-1".into()),
                open_single: false,
                show_finished: true,
                rows: Vec::new(),
                state: TableState::default(),
                loading: None,
                error: None,
            }),
            Sub::Text(log_view("adhoc-2")),
        ];
        let mut gone = Vec::new();
        let previous = [
            ("adhoc-1".to_owned(), "ACTIVE".to_owned()),
            ("adhoc-2".to_owned(), "ACTIVE".to_owned()),
            ("adhoc-3".to_owned(), "ACTIVE".to_owned()),
        ];
        let notes = note_lifecycle(
            &mut stack,
            &mut gone,
            &previous,
            &[worker("adhoc-2", "DELETING")],
        );
        // adhoc-3 has no view: no note, but it is remembered as gone.
        assert_eq!(notes, ["adhoc-1 was deleted", "adhoc-2 is being deleted"]);
        assert_eq!(gone, ["adhoc-1", "adhoc-3"]);
        let Sub::Jobs(jobs) = &stack[0] else { panic!() };
        assert!(
            jobs.error
                .as_deref()
                .unwrap()
                .starts_with("adhoc-1 was deleted")
        );
        // The log's own stream prints the events.
        let Sub::Text(log) = &stack[1] else { panic!() };
        assert!(log.lines.is_empty() && log.exit.is_none());
    }

    #[test]
    fn a_deleted_worker_is_known_by_its_abbreviation_until_a_live_one_matches() {
        let gone = vec!["adhoc-3e19aa".to_owned()];
        assert_eq!(deleted(&gone, &[], "3e19"), Some("adhoc-3e19aa"));
        assert_eq!(
            deleted(&gone, &[worker("adhoc-3e19bb", "ACTIVE")], "3e19"),
            None
        );
        assert_eq!(deleted(&gone, &[], "ffff"), None);
    }

    #[test]
    fn splits_log_arguments() {
        let words = |list: &[&str]| list.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            split_log_args(&words(&["-f", "--topic", "x", "w1", "--plain", "job"])),
            (words(&["w1", "job"]), words(&["-f", "--topic", "x"]))
        );
        assert_eq!(
            split_log_args(&words(&["-g", "error", "-f"])),
            (Vec::new(), words(&["-g", "error", "-f"]))
        );
    }

    #[test]
    fn log_prefixes() {
        let args = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let line = "\x1b[1;31mw1/job-a\x1b[0m hello";
        let (re, rep) = log_prefix(&args(&["logs", "w1", "--follow"])).unwrap();
        assert_eq!(re.replace(line, rep), "\x1b[1;31mjob-a\x1b[0m hello");
        let (re, rep) = log_prefix(&args(&["logs", "w1", "job-a", "--follow"])).unwrap();
        assert_eq!(re.replace(line, rep), "hello");
        assert!(log_prefix(&args(&["logs", "--follow"])).is_none());
        assert!(log_prefix(&args(&["inspect", "w1"])).is_none());
    }

    #[test]
    fn words() {
        assert_eq!(
            split_words(r#"sync w 'a b' "c \" d" e\ f"#).unwrap(),
            ["sync", "w", "a b", "c \" d", "e f"]
        );
        assert_eq!(split_words("--topic ''").unwrap(), ["--topic", ""]);
        assert!(split_words("'x").is_err());
    }
}
