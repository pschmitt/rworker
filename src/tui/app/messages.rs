//! Messages from the background threads and the terminal: the update step of the TUI.

use super::*;
use ratatui::crossterm::event::{Event, KeyEventKind};

impl App {
    pub(super) fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Input(Event::Key(k)) if k.kind != KeyEventKind::Release => self.key(k),
            Msg::Input(Event::Mouse(event)) => self.mouse(event),
            Msg::Input(_) => {}
            Msg::Refreshing => self.refreshing = true,
            Msg::InventoryLive(live) => self.inventory_live = live,
            Msg::Workers { result, took } => {
                self.refreshing = false;
                match result {
                    Ok(list) => {
                        let removed = self.show_history
                            && self.workers.iter().any(|worker| {
                                !list
                                    .iter()
                                    .any(|row| row["name"].as_str() == Some(&worker.name))
                            });
                        let previous: Vec<(String, String)> = self
                            .workers
                            .iter()
                            .map(|worker| (worker.name.clone(), worker.status.clone()))
                            .collect();
                        self.set_workers(&list);
                        if !self.stale {
                            let notes = note_lifecycle(
                                &mut self.stack,
                                &mut self.gone,
                                &previous,
                                &self.workers,
                            );
                            if let Some(note) = notes.last() {
                                self.say(note.clone(), false);
                            }
                        }
                        if removed {
                            self.load_history();
                        }
                        self.refreshed = Some((Instant::now(), took));
                        self.stale = false;
                        self.refresh_error = None;
                        if matches!(self.stack.last(), Some(Sub::Jobs(j)) if j.worker.is_none()) {
                            self.reload_jobs();
                        }
                    }
                    Err(e) => self.refresh_error = Some(e),
                }
            }
            Msg::Line { id, text, err } => {
                if let Some(v) = self.text_view(id) {
                    if !err {
                        if v.seeded {
                            v.clear_lines();
                            v.top = 0;
                            v.seeded = false;
                        }
                        v.has_live_output = true;
                    }
                    v.push_line(text, err);
                }
            }
            Msg::Exit { id } => {
                if let Some(v) = self.text_view(id) {
                    v.exit = Some(v.stream.as_mut().and_then(Stream::code));
                    v.stream = None;
                }
            }
            Msg::Progress { id, stage } => {
                if let Some(Pending::ProvisionSsh { stage: current, .. }) =
                    self.pending.get_mut(&id)
                {
                    *current = stage;
                }
            }
            Msg::Done { id, ok, out, err } => match self.pending.remove(&id) {
                Some(Pending::Status { label, .. }) => {
                    if ok {
                        let detail = proc::last_line(&out);
                        if detail.is_empty() || detail.starts_with('{') || detail.starts_with('[') {
                            self.say(format!("{label}: done"), false);
                        } else {
                            self.say(format!("{label}: {detail}"), false);
                        }
                    } else {
                        let why = proc::last_line(&err);
                        self.say(
                            format!(
                                "{label} failed: {}",
                                if why.is_empty() { "error" } else { &why }
                            ),
                            true,
                        );
                    }
                    let _ = self.refresh.send(());
                }
                Some(Pending::LogPreview(view_id)) => {
                    if ok
                        && let Some(view) = self.text_view(view_id)
                        && !view.has_live_output
                    {
                        // The snapshot goes in front, in order; lines queued
                        // already (stderr, a retry notice) keep theirs.
                        let all: Vec<&str> = out.lines().collect();
                        let start = all.len().saturating_sub(MAX_LINES);
                        for text in all[start..].iter().rev() {
                            view.lines.push_front(((*text).to_owned(), false));
                        }
                        while view.lines.len() > MAX_LINES {
                            view.lines.pop_front();
                        }
                        // Lines went in at the front: the filter cache is stale.
                        view.epoch += 1;
                        view.seeded = true;
                    }
                }
                Some(Pending::PreviewJobs(view_id)) => {
                    if let Some(view) = self.text_view(view_id) {
                        view.jobs_loading = false;
                        view.no_jobs = ok && out.trim().is_empty();
                    }
                }
                Some(Pending::ProvisionSsh { remove, .. }) => {
                    let ready = serde_json::from_str::<Value>(&out)
                        .ok()
                        .filter(|_| ok)
                        .and_then(|info| {
                            Some((
                                info["name"].as_str()?.to_owned(),
                                info["user"].as_str()?.to_owned(),
                            ))
                        });
                    if let Some((name, user)) = ready {
                        let mut args = s(&["__connect-created", &name, &user]);
                        if remove {
                            args.push("--rm".into());
                        }
                        self.ready_ssh = Some(args);
                    } else {
                        let error = proc::last_line(&err);
                        self.say(
                            if error.is_empty() {
                                "Worker provisioning failed".to_owned()
                            } else {
                                error
                            },
                            true,
                        );
                    }
                    let _ = self.refresh.send(());
                }
                Some(Pending::Profiles) => {
                    if let Some(form) = self
                        .create_worker
                        .as_mut()
                        .filter(|form| form.request == id)
                    {
                        let result = if ok {
                            serde_json::from_str(&out).map_err(|error| error.to_string())
                        } else {
                            Err(err)
                        };
                        form.load(result);
                    }
                }
                Some(Pending::History) => {
                    self.history_loading = false;
                    let keep = self.selected().map(|w| w.name.clone());
                    match serde_json::from_str::<Vec<Value>>(&out) {
                        Ok(rows) if ok => {
                            self.history = rows
                                .iter()
                                .map(|row| {
                                    let mut worker = Worker::from(row, &self.owner);
                                    worker.retired = true;
                                    worker.mine = true;
                                    worker.status = row["exit_code"].as_i64().map_or_else(
                                        || "RETIRED".into(),
                                        |code| format!("EXIT {code}"),
                                    );
                                    worker
                                })
                                .collect();
                            self.reselect(keep);
                        }
                        _ if self.show_history => self.say("Could not load worker history", true),
                        _ => {}
                    }
                }
                Some(Pending::ProfileList) => {
                    if let Some(Sub::Profiles(profiles)) = self.stack.last_mut()
                        && profiles.request == id
                    {
                        match serde_json::from_str::<Vec<Value>>(&out) {
                            Ok(rows) if ok && !rows.is_empty() => {
                                profiles.state.select(Some(0));
                                profiles.rows = rows;
                            }
                            Ok(_) if ok => profiles.error = Some("No profiles available".into()),
                            _ => {
                                let reason = proc::last_line(&err);
                                profiles.error = Some(if reason.is_empty() {
                                    "Could not list profiles".into()
                                } else {
                                    reason
                                });
                            }
                        }
                    }
                }
                Some(Pending::JobList) => {
                    let mut single = None;
                    let mut recheck = false;
                    for sub in &mut self.stack {
                        if let Sub::Jobs(j) = sub
                            && j.loading == Some(id)
                        {
                            j.loading = None;
                            // A worker's list fails when the worker is gone:
                            // the next refresh says so in place of the error.
                            recheck |= !ok && j.worker.is_some();
                            let why = proc::last_line(&err);
                            j.error = if why.is_empty() {
                                (!ok).then(|| "could not list jobs".into())
                            } else {
                                Some(why)
                            };
                            if ok {
                                let selected = j
                                    .state
                                    .selected()
                                    .and_then(|index| j.rows.get(index))
                                    .map(|row| (row[0].clone(), row[1].clone()));
                                j.rows = out
                                    .lines()
                                    .filter(|line| !line.is_empty())
                                    .filter_map(|line| {
                                        let mut fields = line
                                            .splitn(if j.worker.is_some() { 4 } else { 5 }, '\t');
                                        let worker =
                                            j.worker.as_deref().or_else(|| fields.next())?;
                                        let job = fields.next()?;
                                        let state = fields.next()?;
                                        if !j.show_finished
                                            && !matches!(state, "running" | "registered")
                                        {
                                            return None;
                                        }
                                        Some([
                                            worker.to_owned(),
                                            job.to_owned(),
                                            state.to_owned(),
                                            fields.next()?.to_owned(),
                                            fields.next().unwrap_or_default().to_owned(),
                                        ])
                                    })
                                    .collect();
                                let n = j.rows.len();
                                let sel = selected
                                    .and_then(|(worker, job)| {
                                        j.rows
                                            .iter()
                                            .position(|row| row[0] == worker && row[1] == job)
                                    })
                                    .unwrap_or_else(|| {
                                        j.state.selected().unwrap_or(0).min(n.saturating_sub(1))
                                    });
                                j.state.select((n > 0).then_some(sel));
                                if j.open_single && n == 1 {
                                    single = Some((j.rows[0][0].clone(), j.rows[0][1].clone()));
                                }
                                j.open_single = false;
                            }
                        }
                    }
                    if recheck {
                        let _ = self.refresh.send(());
                    }
                    if let Some((worker, job)) = single {
                        self.open_text(
                            format!("logs · {worker}/{job}"),
                            vec![
                                "logs".into(),
                                worker,
                                job,
                                "--follow".into(),
                                "--lines".into(),
                                "1000".into(),
                            ],
                        );
                    }
                }
                None => {}
            },
        }
    }
}

/// Note the workers that are being deleted or are gone since the last
/// refresh. Their logs print the lifecycle events themselves (and end once
/// the worker is gone, like `logs WORKER -f`); a job list of a gone worker
/// says so instead of failing. Returns the notes for the views about them.
pub(super) fn note_lifecycle(
    stack: &mut [Sub],
    gone: &mut Vec<String>,
    previous: &[(String, String)],
    current: &[Worker],
) -> Vec<String> {
    let mut notes = Vec::new();
    for (name, status) in previous {
        let now = current
            .iter()
            .find(|w| &w.name == name)
            .map(|w| w.status.as_str());
        let (note, ended) = match now {
            None => {
                if !gone.contains(name) {
                    gone.push(name.clone());
                }
                (format!("{name} was deleted"), true)
            }
            Some("DELETING") if status != "DELETING" => (format!("{name} is being deleted"), false),
            _ => continue,
        };
        let mut shown = false;
        for sub in stack.iter_mut() {
            match sub {
                Sub::Text(view) if view.worker.as_deref().is_some_and(|w| refers(w, name)) => {
                    shown = true;
                }
                Sub::Jobs(jobs) if jobs.worker.as_deref().is_some_and(|w| refers(w, name)) => {
                    if ended {
                        jobs.error = Some(gone_jobs(name));
                        jobs.loading = None;
                    }
                    shown = true;
                }
                _ => {}
            }
        }
        if shown {
            notes.push(note);
        }
    }
    notes
}

pub(super) fn gone_jobs(name: &str) -> String {
    format!(
        "{name} was deleted; its jobs went with it (retained logs: rworker logs --cached {name})"
    )
}
