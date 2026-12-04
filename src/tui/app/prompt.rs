//! The one-line prompt: its keys and what a submitted line does.

use super::*;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

impl App {
    pub(super) fn prompt_key(&mut self, k: KeyEvent) {
        let Some(p) = self.prompt.as_mut() else {
            return;
        };
        match k.code {
            KeyCode::Esc => {
                let kind = p.kind.clone();
                self.prompt = None;
                match kind {
                    PromptKind::Filter => {
                        self.filter.clear();
                        let keep = self.selected().map(|w| w.name.clone());
                        self.reselect(keep);
                    }
                    PromptKind::TextFilter => {
                        if let Some(Sub::Text(v)) = self.stack.last_mut() {
                            v.filter.clear();
                        }
                    }
                    _ => {}
                }
                return;
            }
            KeyCode::Enter => {
                let p = self.prompt.take().expect("prompt");
                self.submit(p);
                return;
            }
            _ => create::edit(&mut p.input, &mut p.cursor, k),
        }
        // Filters apply while typing.
        let (kind, input) = (p.kind.clone(), p.input.clone());
        match kind {
            PromptKind::Filter => {
                let keep = self.selected().map(|w| w.name.clone());
                self.filter = input;
                self.reselect(keep);
            }
            PromptKind::TextFilter => {
                if let Some(Sub::Text(v)) = self.stack.last_mut() {
                    v.filter = input;
                    v.follow = true;
                }
            }
            _ => {}
        }
    }

    pub(super) fn submit(&mut self, p: Prompt) {
        let input = p.input.trim().to_string();
        match p.kind {
            PromptKind::Filter | PromptKind::TextFilter => {}
            PromptKind::Extend(w) if !input.is_empty() => {
                self.act(
                    vec!["extend".into(), w.clone(), "--ttl".into(), input.clone()],
                    format!("extend {w} by {input}"),
                );
            }
            PromptKind::Topic(w) => {
                let mut args = vec!["topic".to_string(), w.clone()];
                if !self.workers.iter().any(|x| x.name == w && x.mine) {
                    args.push("--force".into());
                }
                args.push(input);
                self.act(args, format!("topic of {w}"));
            }
            PromptKind::Claim(w) => {
                let mut args = vec!["claim".to_string(), w.clone()];
                if !self.workers.iter().any(|x| x.name == w && x.mine) {
                    args.push("--force".into());
                }
                if !input.is_empty() {
                    args.extend(["--topic".into(), input]);
                }
                self.act(args, format!("claim {w}"));
            }
            PromptKind::Start(w) if !input.is_empty() => {
                self.ask(
                    PromptKind::StartTopic(w, input),
                    "start job: topic",
                    "",
                    "what the job is for; empty leaves it out",
                );
            }
            PromptKind::StartTopic(w, command) => {
                let label = format!("start on {w}");
                self.act(s(&["start", &w, "--topic", &input, "--", &command]), label);
                self.reload_jobs();
            }
            PromptKind::Command if !input.is_empty() => match split_words(&input) {
                Ok(mut words) => {
                    if words.first().map(String::as_str) == Some("rworker") {
                        words.remove(0);
                    }
                    let interactive =
                        matches!(words.first().map(String::as_str), Some("ssh" | "tui"))
                            || words.iter().any(|w| w == "--ssh")
                            || (words.first().map(String::as_str) == Some("prune")
                                && !words.iter().any(|w| {
                                    matches!(
                                        w.as_str(),
                                        "-y" | "--yes" | "-n" | "--dry-run" | "--json" | "-j"
                                    )
                                }));
                    if interactive {
                        self.suspend = Some(words);
                    } else {
                        self.open_text(input, words);
                    }
                }
                Err(e) => self.say(e, true),
            },
            _ => {}
        }
    }
}

/// Shell-like words: whitespace splits, quotes and backslashes group.
pub fn split_words(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut any = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                any = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(x) => cur.push(x),
                        None => return Err("unterminated '".into()),
                    }
                }
            }
            '"' => {
                any = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(x) => cur.push(x),
                            None => return Err("unterminated \"".into()),
                        },
                        Some(x) => cur.push(x),
                        None => return Err("unterminated \"".into()),
                    }
                }
            }
            '\\' => {
                any = true;
                if let Some(x) = chars.next() {
                    cur.push(x);
                }
            }
            c if c.is_whitespace() => {
                if any {
                    words.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                any = true;
                cur.push(c);
            }
        }
    }
    if any {
        words.push(cur);
    }
    Ok(words)
}
