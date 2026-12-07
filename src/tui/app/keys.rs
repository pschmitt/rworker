//! Key handling per view.

use super::*;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

impl App {
    pub(super) fn key(&mut self, k: KeyEvent) {
        self.last_click = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // Legacy terminals encode Alt+Shift+Q as Escape followed by Q.
        let alt_shift_q = k.modifiers.contains(KeyModifiers::ALT)
            && !ctrl
            && (k.code == KeyCode::Char('Q')
                || (k.code == KeyCode::Char('q') && k.modifiers.contains(KeyModifiers::SHIFT)));
        if (ctrl && k.code == KeyCode::Char('c')) || alt_shift_q {
            self.quit = true;
            return;
        }
        if self.help {
            match k.code {
                KeyCode::Down => self.help_top = self.help_top.saturating_add(1),
                KeyCode::Up => self.help_top = self.help_top.saturating_sub(1),
                KeyCode::PageDown => self.help_top = self.help_top.saturating_add(10),
                KeyCode::PageUp => self.help_top = self.help_top.saturating_sub(10),
                _ => self.help = false,
            }
            return;
        }
        if k.code == KeyCode::F(1)
            || (k.code == KeyCode::Char('?')
                && self.prompt.is_none()
                && self
                    .create_worker
                    .as_ref()
                    .is_none_or(|form| form.input(form.focus).is_none()))
        {
            self.help = true;
            self.help_top = 0;
            return;
        }
        let ssh_busy = self.provisioning_ssh().is_some() || self.ready_ssh.is_some();
        if let Some(form) = &mut self.create_worker {
            match k.code {
                KeyCode::Esc => self.create_worker = None,
                KeyCode::Enter => match form.submission() {
                    Ok((args, After::Create)) => {
                        self.create_worker = None;
                        self.act(args, "new worker");
                    }
                    Ok((_, _)) if ssh_busy => {
                        form.error = Some("An SSH worker is already provisioning.".into());
                    }
                    Ok((mut args, after)) => {
                        self.create_worker = None;
                        let id = self.id();
                        let remove = after == After::SshAndDelete;
                        self.pending.insert(
                            id,
                            Pending::ProvisionSsh {
                                remove,
                                stage: "REQUESTING".into(),
                                started: Instant::now(),
                            },
                        );
                        args[0] = "__tui-provision-ssh".into();
                        if remove {
                            args.insert(1, "--rm".into());
                        }
                        proc::action(id, args, self.tx.clone());
                    }
                    Err(error) => form.error = Some(error),
                },
                _ => form.key(k),
            }
            return;
        }
        if self.prompt.is_some() {
            self.prompt_key(k);
            return;
        }
        if let Some(c) = self.confirm.take() {
            match k.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => self.act(c.args, c.label),
                _ => self.say("cancelled", false),
            }
            return;
        }
        match k.code {
            KeyCode::Char('n') if k.modifiers.is_empty() => {
                self.plain = !self.plain;
                return;
            }
            KeyCode::Char(':') => {
                self.ask(
                    PromptKind::Command,
                    "rworker",
                    "",
                    "e.g. sync NAME ~/src · ssh takes the terminal",
                );
                return;
            }
            _ => {}
        }
        // Left goes back and Right opens the selection, like Backspace and
        // Enter.
        let k = match k.code {
            KeyCode::Left if k.modifiers.is_empty() => KeyEvent::from(KeyCode::Backspace),
            KeyCode::Right if k.modifiers.is_empty() => KeyEvent::from(KeyCode::Enter),
            _ => k,
        };
        match self.stack.last() {
            None => self.workers_key(k),
            Some(Sub::Jobs(_)) => self.jobs_key(k),
            Some(Sub::Profiles(_)) => self.profiles_key(k),
            Some(Sub::Text(_)) => self.text_key(k),
        }
    }

    pub(super) fn workers_key(&mut self, k: KeyEvent) {
        let n = self.visible().len();
        let sel = self.table.selected().unwrap_or(0);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let selected = self.selected();
        let retired = selected.is_some_and(|worker| worker.retired);
        let name = selected.map(|worker| worker.name.clone());
        if retired && matches!(k.code, KeyCode::Enter | KeyCode::Char('l' | 'o')) {
            if let Some(name) = &name {
                self.open_text(
                    format!("cached logs · {name}"),
                    s(&["logs", name, "--cached", "--lines", "1000"]),
                );
            }
            return;
        }
        if retired
            && matches!(
                k.code,
                KeyCode::Delete
                    | KeyCode::Char('s' | 'i' | 'I' | 'p' | 'b' | 'y' | 'e' | 't' | 'K' | 'N')
            )
            || retired && k.code == KeyCode::Char('d') && !ctrl
        {
            self.say("Worker is retired. Cached logs are available.", false);
            return;
        }
        let need = |app: &mut App| -> Option<String> {
            if name.is_none() {
                app.say("no worker selected", true);
            }
            name.clone()
        };
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc => {
                if !self.filter.is_empty() || self.mine_only {
                    self.filter.clear();
                    self.mine_only = false;
                    self.reselect(name.clone());
                }
            }
            KeyCode::Char('J') => self.open_view(View::Jobs),
            KeyCode::Char('h') => self.toggle_history(),
            KeyCode::Down | KeyCode::Char('j') if n > 0 => {
                self.table.select(Some((sel + 1).min(n - 1)))
            }
            KeyCode::Up | KeyCode::Char('k') if n > 0 => {
                self.table.select(Some(sel.saturating_sub(1)))
            }
            KeyCode::Home | KeyCode::Char('g') if n > 0 => self.table.select(Some(0)),
            KeyCode::End | KeyCode::Char('G') if n > 0 => self.table.select(Some(n - 1)),
            KeyCode::PageDown if n > 0 => self.table.select(Some((sel + 10).min(n - 1))),
            KeyCode::PageUp if n > 0 => self.table.select(Some(sel.saturating_sub(10))),
            KeyCode::Char('d') if ctrl && n > 0 => self.table.select(Some((sel + 10).min(n - 1))),
            KeyCode::Char('u') if ctrl && n > 0 => self.table.select(Some(sel.saturating_sub(10))),
            KeyCode::Char('/') => {
                let f = self.filter.clone();
                self.ask(
                    PromptKind::Filter,
                    "filter",
                    &f,
                    "name, topic, agent, owner, …",
                );
            }
            KeyCode::Char('m') => {
                self.mine_only = !self.mine_only;
                self.reselect(name.clone());
            }
            KeyCode::Char('r') => {
                if self.show_history {
                    self.load_history();
                }
                let _ = self.refresh.send(());
            }
            KeyCode::Char('L') => self.open_view(View::Logs),
            KeyCode::Char('E') => self.open_view(View::Events),
            KeyCode::Char('P') => self.open_view(View::Profiles),
            KeyCode::Char('c') => {
                let id = self.id();
                self.create_worker = Some(CreateWorker::new(id));
                self.pending.insert(id, Pending::Profiles);
                proc::action(id, s(&["profiles", "--json"]), self.tx.clone());
            }
            KeyCode::Char('X') => {
                let mine: Vec<String> = self
                    .workers
                    .iter()
                    .filter(|w| w.mine)
                    .map(|w| w.name.clone())
                    .collect();
                if mine.is_empty() {
                    self.say("none of the ad-hoc workers is yours", false);
                } else {
                    self.confirm = Some(Confirm {
                        text: format!(
                            "Delete all {} of your ad-hoc workers?\n{}",
                            mine.len(),
                            mine.join(" ")
                        ),
                        args: s(&["prune", "--yes"]),
                        label: format!("prune {} workers", mine.len()),
                    });
                }
            }
            KeyCode::Enter | KeyCode::Char('o') => {
                if let Some(w) = need(self) {
                    self.open_jobs(Some(w));
                    if let Some(Sub::Jobs(j)) = self.stack.last_mut() {
                        j.open_single = true;
                    }
                }
            }
            KeyCode::Char('l') => {
                if let Some(w) = need(self) {
                    self.open_text(
                        format!("logs · {w}"),
                        vec!["logs".into(), w, "--follow".into()],
                    );
                }
            }
            KeyCode::Char('i') => {
                if let Some(w) = need(self) {
                    self.open_text(format!("inspect · {w}"), vec!["inspect".into(), w]);
                }
            }
            KeyCode::Char('I') => {
                if let Some(w) = need(self) {
                    self.open_text(
                        format!("inspect --boot · {w}"),
                        vec!["inspect".into(), w, "--boot".into()],
                    );
                }
            }
            KeyCode::Char('p') => {
                if let Some(w) = need(self) {
                    self.open_text(format!("ps · {w}"), vec!["ps".into(), w, "--long".into()]);
                }
            }
            KeyCode::Char('b') => {
                if let Some(w) = need(self) {
                    self.open_text(
                        format!("builder · {w}"),
                        vec!["setup".into(), "nix-builder".into(), w],
                    );
                }
            }
            KeyCode::Char('s') => {
                if let Some(w) = need(self) {
                    self.suspend = Some(vec!["ssh".into(), w]);
                }
            }
            KeyCode::Char('y') => {
                if let Some(w) = need(self) {
                    copy(&w);
                    self.say(format!("copied {w}"), false);
                }
            }
            KeyCode::Char('e') => {
                if let Some(w) = need(self) {
                    self.ask(
                        PromptKind::Extend(w),
                        "extend: new lifetime from now",
                        "2h",
                        "e.g. 90m, 4h, 24h",
                    );
                }
            }
            KeyCode::Char('t') => {
                if let Some(w) = self.selected().map(|w| (w.name.clone(), w.topic.clone())) {
                    self.ask(PromptKind::Topic(w.0), "topic", &w.1, "empty clears it");
                }
            }
            KeyCode::Char('C') => {
                if let Some(w) = self.selected().map(|w| (w.name.clone(), w.topic.clone())) {
                    self.ask(
                        PromptKind::Claim(w.0),
                        "claim: new topic",
                        &w.1,
                        "take the worker over",
                    );
                }
            }
            KeyCode::Char(key @ ('K' | 'N')) => {
                if let Some(w) = need(self) {
                    let (args, label, what) = if key == 'K' {
                        (
                            vec!["setup".into(), "niks3-token".into(), w.clone()],
                            format!("niks3 token for {w}"),
                            "Issue a new cache push token to",
                        )
                    } else {
                        (
                            vec!["setup".into(), "nix-cache".into(), w.clone()],
                            format!("nix-cache {w}"),
                            "Push the Nix cache credentials to",
                        )
                    };
                    // These put credentials on the worker: ask first.
                    self.confirm = Some(Confirm {
                        text: format!("{what} {w}?"),
                        label,
                        args,
                    });
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(w) = self.selected() {
                    let force = !w.mine;
                    let mut args = vec!["down".to_string(), w.name.clone()];
                    if force {
                        args.push("--force".into());
                    }
                    let whose = if crate::table::is_pool(&w.raw) {
                        format!(" This is a {} pool worker: its builds fail.", w.kind)
                    } else if force {
                        format!(
                            " It belongs to {}.",
                            if w.owner.is_empty() {
                                "someone else"
                            } else {
                                &w.owner
                            }
                        )
                    } else {
                        String::new()
                    };
                    self.confirm = Some(Confirm {
                        text: format!("Delete {}?{whose}", w.name),
                        label: format!("down {}", w.name),
                        args,
                    });
                }
            }
            _ => {}
        }
    }

    pub(super) fn jobs_key(&mut self, k: KeyEvent) {
        let Some(Sub::Jobs(j)) = self.stack.last_mut() else {
            return;
        };
        let n = j.rows.len();
        let sel = j.state.selected().unwrap_or(0);
        let row = j.state.selected().and_then(|index| j.rows.get(index));
        let job = row.map(|row| row[1].clone());
        let worker = row.map(|row| row[0].clone()).or_else(|| j.worker.clone());
        match k.code {
            KeyCode::Char('J' | 'W') => self.show_workers(),
            KeyCode::Char('d') => {
                j.show_finished = !j.show_finished;
                if j.show_finished {
                    self.reload_jobs();
                } else {
                    j.rows
                        .retain(|row| matches!(row[2].as_str(), "running" | "registered"));
                    j.state.select((!j.rows.is_empty()).then_some(0));
                }
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace | KeyCode::Char('h') => {
                self.stack.pop();
            }
            KeyCode::Down | KeyCode::Char('j') if n > 0 => {
                j.state.select(Some((sel + 1).min(n - 1)))
            }
            KeyCode::Up | KeyCode::Char('k') if n > 0 => {
                j.state.select(Some(sel.saturating_sub(1)))
            }
            KeyCode::Char('g') if n > 0 => j.state.select(Some(0)),
            KeyCode::Char('G') if n > 0 => j.state.select(Some(n - 1)),
            KeyCode::Char('r') => self.reload_jobs(),
            KeyCode::Enter | KeyCode::Char('l') if worker.is_some() => {
                let worker = worker.unwrap_or_default();
                if let Some(job) = job.filter(|_| k.code == KeyCode::Enter) {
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
                } else {
                    self.open_text(
                        format!("logs · {worker}"),
                        vec!["logs".into(), worker, "--follow".into()],
                    );
                }
            }
            KeyCode::Char('p') if worker.is_some() => {
                let worker = worker.unwrap_or_default();
                self.open_text(
                    format!("ps · {worker}"),
                    vec!["ps".into(), worker, "--long".into()],
                );
            }
            KeyCode::Char('c') if worker.is_some() => self.ask(
                PromptKind::Start(worker.unwrap_or_default()),
                "start job: command",
                "",
                "runs from ~ on the worker; output goes to its log",
            ),
            KeyCode::Char('s') if worker.is_some() => {
                self.suspend = Some(vec!["ssh".into(), worker.unwrap_or_default()])
            }
            _ => {}
        }
    }

    pub(super) fn create_from_selected_profile(&mut self) {
        let Some(Sub::Profiles(profiles)) = self.stack.last() else {
            return;
        };
        let selected = profiles.state.selected().unwrap_or(0);
        if selected < profiles.rows.len() {
            self.create_worker = Some(CreateWorker::from_profile_rows(
                profiles.rows.clone(),
                selected,
            ));
        }
    }

    pub(super) fn profiles_key(&mut self, k: KeyEvent) {
        let Some(Sub::Profiles(profiles)) = self.stack.last_mut() else {
            return;
        };
        let selected = profiles.state.selected().unwrap_or(0);
        let count = profiles.rows.len();
        match k.code {
            KeyCode::Esc | KeyCode::Char('q' | 'h') | KeyCode::Backspace => {
                self.stack.pop();
            }
            KeyCode::Down | KeyCode::Char('j') if count > 0 => {
                profiles.state.select(Some((selected + 1).min(count - 1)));
            }
            KeyCode::Up | KeyCode::Char('k') if count > 0 => {
                profiles.state.select(Some(selected.saturating_sub(1)));
            }
            KeyCode::Home | KeyCode::Char('g') if count > 0 => profiles.state.select(Some(0)),
            KeyCode::End | KeyCode::Char('G') if count > 0 => {
                profiles.state.select(Some(count - 1))
            }
            KeyCode::Char('c') => self.create_from_selected_profile(),
            KeyCode::Enter | KeyCode::Char('i') => {
                if let Some(name) = profiles
                    .rows
                    .get(selected)
                    .and_then(|row| row["name"].as_str())
                {
                    let title = format!("profile · {name}");
                    let args = s(&["profiles", name]);
                    let mut details = self.text_stream(title, args);
                    details.wrap = true;
                    details.follow = false;
                    self.stack.push(Sub::Text(details));
                }
            }
            _ => {}
        }
    }

    pub(super) fn text_key(&mut self, k: KeyEvent) {
        // `rworker logs -f`: q quits, like leaving any log stream; Esc and
        // the other back keys lead to the rest of the TUI.
        if k.code == KeyCode::Char('q') && self.logs_start && self.stack.len() == 1 {
            self.quit = true;
            return;
        }
        let Some(Sub::Text(v)) = self.stack.last_mut() else {
            return;
        };
        let page = v.height.max(2) - 1;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let down = |v: &mut TextView, by: usize| {
            v.top += by;
            // The draw clamps and turns following back on at the bottom.
        };
        let up = |v: &mut TextView, by: usize| {
            v.follow = false;
            v.top = v.top.saturating_sub(by);
        };
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace | KeyCode::Char('h') => {
                if k.code == KeyCode::Esc && !v.filter.is_empty() {
                    v.filter.clear();
                    v.follow = true;
                } else {
                    self.stack.pop();
                    if self.stack.is_empty() {
                        self.show_workers();
                    }
                }
            }
            KeyCode::Down | KeyCode::Char('j') => down(v, 1),
            KeyCode::Up | KeyCode::Char('k') => up(v, 1),
            KeyCode::PageDown => down(v, page),
            KeyCode::PageUp => up(v, page),
            KeyCode::Char('d') if ctrl => down(v, page / 2),
            KeyCode::Char('u') if ctrl => up(v, page / 2),
            KeyCode::Home | KeyCode::Char('g') => up(v, usize::MAX),
            KeyCode::End | KeyCode::Char('G') => v.follow = true,
            KeyCode::Char('f' | ' ') => v.follow = !v.follow,
            KeyCode::Char('J') => {
                let worker = v.worker.clone();
                self.open_jobs(worker);
            }
            KeyCode::Char('W') => self.show_workers(),
            KeyCode::Char('w') => v.wrap = !v.wrap,
            KeyCode::Char('c') => {
                v.clear_lines();
                v.top = 0;
            }
            KeyCode::Char('/') => {
                let f = v.filter.clone();
                self.ask(
                    PromptKind::TextFilter,
                    "filter lines",
                    &f,
                    "case-insensitive text",
                );
            }
            _ => {}
        }
    }
}
