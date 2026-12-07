//! Key handling: how keys move the selection, open and close prompts, views
//! and confirmations. Keys that would start a background `rworker` run are
//! only checked up to the question they ask (the confirmation or prompt
//! holds the arguments); nothing here spawns a process.

use super::tests::log_view;
use super::*;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

fn app() -> App {
    let (tx, _rx) = mpsc::channel();
    let (refresh, _refreshed) = mpsc::channel();
    let mut app = App::new(
        "control.example.com".into(),
        "me".into(),
        false,
        tx,
        refresh,
    );
    app.set_workers(&[
        json!({"name": "adhoc-a", "kind": "adhoc", "owner": "me", "status": "active",
               "topic": "build"}),
        json!({"name": "adhoc-b", "kind": "adhoc", "owner": "you", "status": "active",
               "topic": "test"}),
        json!({"name": "adhoc-c", "kind": "adhoc", "owner": "me", "status": "active",
               "topic": "docs"}),
    ]);
    app
}

fn press(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn ctrl(app: &mut App, c: char) {
    app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn selected(app: &App) -> Option<&str> {
    app.selected().map(|w| w.name.as_str())
}

fn flash(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

fn jobs_view(rows: &[[&str; 5]]) -> Sub {
    Sub::Jobs(Jobs {
        worker: None,
        open_single: false,
        show_finished: false,
        rows: rows.iter().map(|r| r.map(String::from)).collect(),
        state: TableState::default().with_selected(Some(0)),
        loading: None,
        error: None,
    })
}

fn jobs_selected(app: &App) -> Option<usize> {
    match app.stack.last() {
        Some(Sub::Jobs(jobs)) => jobs.state.selected(),
        _ => None,
    }
}

fn text_view(app: &App) -> &TextView {
    match app.stack.last() {
        Some(Sub::Text(view)) => view,
        _ => panic!("no text view on top"),
    }
}

#[test]
fn quit_keys() {
    let mut a = app();
    press(&mut a, KeyCode::Char('q'));
    assert!(a.quit);

    // Ctrl-C quits from everywhere, an open prompt included.
    let mut a = app();
    press(&mut a, KeyCode::Char('/'));
    ctrl(&mut a, 'c');
    assert!(a.quit);

    // Alt+Shift+Q, as legacy terminals send it.
    let mut a = app();
    a.key(KeyEvent::new(
        KeyCode::Char('Q'),
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    ));
    assert!(a.quit);
}

#[test]
fn selection_moves_and_stops_at_the_ends() {
    let mut a = app();
    assert_eq!(selected(&a), Some("adhoc-a"));
    press(&mut a, KeyCode::Char('j'));
    assert_eq!(selected(&a), Some("adhoc-b"));
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::Down);
    assert_eq!(selected(&a), Some("adhoc-c"), "stays on the last row");
    press(&mut a, KeyCode::Char('k'));
    assert_eq!(selected(&a), Some("adhoc-b"));
    press(&mut a, KeyCode::Char('g'));
    assert_eq!(selected(&a), Some("adhoc-a"));
    press(&mut a, KeyCode::Up);
    assert_eq!(selected(&a), Some("adhoc-a"), "stays on the first row");
    press(&mut a, KeyCode::Char('G'));
    assert_eq!(selected(&a), Some("adhoc-c"));
    press(&mut a, KeyCode::PageUp);
    assert_eq!(selected(&a), Some("adhoc-a"));
    press(&mut a, KeyCode::PageDown);
    assert_eq!(selected(&a), Some("adhoc-c"));
    ctrl(&mut a, 'u');
    assert_eq!(selected(&a), Some("adhoc-a"));
    ctrl(&mut a, 'd');
    assert_eq!(selected(&a), Some("adhoc-c"));
}

#[test]
fn an_empty_list_survives_navigation_and_asks_for_a_worker() {
    let mut a = app();
    a.set_workers(&[]);
    for key in [KeyCode::Char('j'), KeyCode::Char('G'), KeyCode::Char('g')] {
        press(&mut a, key);
    }
    assert_eq!(a.table.selected(), None);
    press(&mut a, KeyCode::Char('d'));
    assert!(a.confirm.is_none());
    press(&mut a, KeyCode::Char('e'));
    assert!(a.prompt.is_none());
    assert_eq!(flash(&a), "no worker selected");
    assert!(a.flash.as_ref().is_some_and(|f| f.error));
}

#[test]
fn help_opens_scrolls_and_closes_on_any_other_key() {
    let mut a = app();
    press(&mut a, KeyCode::Char('?'));
    assert!(a.help);
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::PageDown);
    assert_eq!(a.help_top, 12);
    press(&mut a, KeyCode::Up);
    assert_eq!(a.help_top, 11);
    press(&mut a, KeyCode::PageUp);
    press(&mut a, KeyCode::PageUp);
    assert_eq!(a.help_top, 0, "does not scroll above the top");
    assert!(a.help);
    press(&mut a, KeyCode::Char('x'));
    assert!(!a.help);
    assert!(!a.quit);

    // F1 works while a prompt is open; `?` is then text for the prompt.
    press(&mut a, KeyCode::Char('/'));
    press(&mut a, KeyCode::Char('?'));
    assert!(!a.help);
    assert_eq!(a.prompt.as_ref().map(|p| p.input.as_str()), Some("?"));
    press(&mut a, KeyCode::F(1));
    assert!(a.help);
}

#[test]
fn the_plain_and_mine_toggles() {
    let mut a = app();
    press(&mut a, KeyCode::Char('n'));
    assert!(a.plain);
    press(&mut a, KeyCode::Char('n'));
    assert!(!a.plain);

    press(&mut a, KeyCode::Char('j'));
    assert_eq!(selected(&a), Some("adhoc-b"));
    press(&mut a, KeyCode::Char('m'));
    assert!(a.mine_only);
    let names: Vec<_> = a.visible().iter().map(|w| w.name.clone()).collect();
    assert_eq!(names, ["adhoc-a", "adhoc-c"]);
    assert!(a.selected().is_some(), "a selection survives the filter");
    // Esc leaves the filter again.
    press(&mut a, KeyCode::Esc);
    assert!(!a.mine_only);
    assert_eq!(a.visible().len(), 3);
}

#[test]
fn the_filter_applies_while_typing_and_esc_drops_it() {
    let mut a = app();
    press(&mut a, KeyCode::Char('/'));
    assert!(matches!(
        a.prompt.as_ref().map(|p| &p.kind),
        Some(PromptKind::Filter)
    ));
    type_text(&mut a, "docs");
    assert_eq!(a.filter, "docs");
    assert_eq!(selected(&a), Some("adhoc-c"));
    press(&mut a, KeyCode::Backspace);
    assert_eq!(a.filter, "doc");

    // Enter keeps the filter and closes the prompt.
    press(&mut a, KeyCode::Enter);
    assert!(a.prompt.is_none());
    assert_eq!(a.filter, "doc");
    assert_eq!(a.visible().len(), 1);

    // The prompt starts with the current filter; Esc clears it.
    press(&mut a, KeyCode::Char('/'));
    assert_eq!(a.prompt.as_ref().map(|p| p.input.as_str()), Some("doc"));
    press(&mut a, KeyCode::Esc);
    assert!(a.prompt.is_none());
    assert_eq!(a.filter, "");
    assert_eq!(a.visible().len(), 3);
}

#[test]
fn delete_asks_first_and_forces_only_other_peoples_workers() {
    let mut a = app();
    press(&mut a, KeyCode::Char('d'));
    let confirm = a.confirm.as_ref().expect("confirmation");
    assert_eq!(confirm.args, ["down", "adhoc-a"]);
    assert_eq!(confirm.label, "down adhoc-a");
    // Any key but y or Enter cancels it.
    press(&mut a, KeyCode::Char('n'));
    assert!(a.confirm.is_none());
    assert_eq!(flash(&a), "cancelled");

    press(&mut a, KeyCode::Char('j'));
    press(&mut a, KeyCode::Delete);
    let confirm = a.confirm.as_ref().expect("confirmation");
    assert_eq!(confirm.args, ["down", "adhoc-b", "--force"]);
    assert!(confirm.text.contains("belongs to you"), "{}", confirm.text);
    press(&mut a, KeyCode::Esc);
    assert!(a.confirm.is_none());
    assert_eq!(a.workers.len(), 3, "nothing is deleted locally");
}

#[test]
fn credential_and_prune_actions_ask_first() {
    let mut a = app();
    press(&mut a, KeyCode::Char('K'));
    let confirm = a.confirm.take().expect("confirmation");
    assert_eq!(confirm.args, ["setup", "niks3-token", "adhoc-a"]);
    press(&mut a, KeyCode::Char('N'));
    let confirm = a.confirm.take().expect("confirmation");
    assert_eq!(confirm.args, ["setup", "nix-cache", "adhoc-a"]);

    press(&mut a, KeyCode::Char('X'));
    let confirm = a.confirm.as_ref().expect("confirmation");
    assert_eq!(confirm.args, ["prune", "--yes"]);
    assert!(
        confirm.text.contains("adhoc-a adhoc-c") && !confirm.text.contains("adhoc-b"),
        "only my workers: {}",
        confirm.text
    );

    // Without workers of mine there is nothing to ask.
    let mut a = app();
    a.mine_only = false;
    a.set_workers(&[json!({"name": "adhoc-b", "kind": "adhoc", "owner": "you"})]);
    press(&mut a, KeyCode::Char('X'));
    assert!(a.confirm.is_none());
    assert_eq!(flash(&a), "none of the ad-hoc workers is yours");
}

#[test]
fn extend_topic_and_claim_prompts_start_with_the_current_values() {
    let mut a = app();
    press(&mut a, KeyCode::Char('e'));
    let prompt = a.prompt.as_ref().expect("prompt");
    assert!(matches!(&prompt.kind, PromptKind::Extend(w) if w == "adhoc-a"));
    assert_eq!(prompt.input, "2h");
    assert_eq!(prompt.cursor, 2);
    press(&mut a, KeyCode::Esc);
    assert!(a.prompt.is_none());

    press(&mut a, KeyCode::Char('t'));
    let prompt = a.prompt.as_ref().expect("prompt");
    assert!(matches!(&prompt.kind, PromptKind::Topic(w) if w == "adhoc-a"));
    assert_eq!(prompt.input, "build");
    press(&mut a, KeyCode::Esc);

    press(&mut a, KeyCode::Char('C'));
    let prompt = a.prompt.as_ref().expect("prompt");
    assert!(matches!(&prompt.kind, PromptKind::Claim(w) if w == "adhoc-a"));
    assert_eq!(prompt.input, "build");
}

#[test]
fn prompt_editing_moves_the_cursor() {
    let mut a = app();
    press(&mut a, KeyCode::Char('e'));
    press(&mut a, KeyCode::Backspace);
    press(&mut a, KeyCode::Backspace);
    type_text(&mut a, "90m");
    press(&mut a, KeyCode::Left);
    press(&mut a, KeyCode::Char('1'));
    let prompt = a.prompt.as_ref().expect("prompt");
    assert_eq!(prompt.input, "901m");
    assert_eq!(prompt.cursor, 3);
}

#[test]
fn the_command_prompt_decides_between_a_run_and_the_terminal() {
    let mut a = app();
    press(&mut a, KeyCode::Char(':'));
    assert!(matches!(
        a.prompt.as_ref().map(|p| &p.kind),
        Some(PromptKind::Command)
    ));
    type_text(&mut a, "rworker ssh adhoc-a");
    press(&mut a, KeyCode::Enter);
    assert!(a.prompt.is_none());
    assert_eq!(a.suspend.take(), Some(s(&["ssh", "adhoc-a"])));

    // `prune` without a confirmation flag may ask a question: terminal.
    press(&mut a, KeyCode::Char(':'));
    type_text(&mut a, "prune");
    press(&mut a, KeyCode::Enter);
    assert_eq!(a.suspend.take(), Some(s(&["prune"])));

    // Unbalanced quotes are an error and open nothing.
    press(&mut a, KeyCode::Char(':'));
    type_text(&mut a, "topic 'unclosed");
    press(&mut a, KeyCode::Enter);
    assert!(a.suspend.is_none());
    assert!(a.stack.is_empty());
    assert!(a.flash.as_ref().is_some_and(|f| f.error), "{}", flash(&a));

    // An empty line does nothing.
    press(&mut a, KeyCode::Char(':'));
    press(&mut a, KeyCode::Enter);
    assert!(a.prompt.is_none() && a.suspend.is_none() && a.stack.is_empty());
}

#[test]
fn ssh_key_hands_the_terminal_over() {
    let mut a = app();
    press(&mut a, KeyCode::Char('j'));
    press(&mut a, KeyCode::Char('s'));
    assert_eq!(a.suspend, Some(s(&["ssh", "adhoc-b"])));
}

#[test]
fn retired_workers_only_open_their_cached_logs() {
    let mut a = app();
    a.workers[0].retired = true;
    press(&mut a, KeyCode::Char('d'));
    assert!(a.confirm.is_none());
    assert_eq!(flash(&a), "Worker is retired. Cached logs are available.");
}

#[test]
fn text_view_keys_scroll_follow_and_wrap() {
    let mut a = app();
    let mut view = log_view("adhoc-a");
    view.height = 11;
    a.stack.push(Sub::Text(view));

    press(&mut a, KeyCode::Char('j'));
    assert_eq!(text_view(&a).top, 1);
    assert!(text_view(&a).follow, "scrolling down does not stop follow");
    press(&mut a, KeyCode::PageDown);
    assert_eq!(text_view(&a).top, 11);
    ctrl(&mut a, 'u');
    assert_eq!(text_view(&a).top, 6);
    assert!(!text_view(&a).follow);
    press(&mut a, KeyCode::Char('k'));
    assert_eq!(text_view(&a).top, 5);
    press(&mut a, KeyCode::Char('g'));
    assert_eq!(text_view(&a).top, 0);
    press(&mut a, KeyCode::Char('G'));
    assert!(text_view(&a).follow);
    press(&mut a, KeyCode::Char('f'));
    assert!(!text_view(&a).follow);
    press(&mut a, KeyCode::Char(' '));
    assert!(text_view(&a).follow);
    press(&mut a, KeyCode::Char('w'));
    assert!(text_view(&a).wrap);

    if let Some(Sub::Text(view)) = a.stack.last_mut() {
        view.push_line("one".into(), false);
    }
    press(&mut a, KeyCode::Char('c'));
    assert!(text_view(&a).lines.is_empty());
}

#[test]
fn text_view_filter_prompt_follows_the_prompt_and_esc_goes_back() {
    let mut a = app();
    a.stack.push(Sub::Text(log_view("adhoc-a")));
    press(&mut a, KeyCode::Char('/'));
    assert!(matches!(
        a.prompt.as_ref().map(|p| &p.kind),
        Some(PromptKind::TextFilter)
    ));
    type_text(&mut a, "err");
    assert_eq!(text_view(&a).filter, "err");
    press(&mut a, KeyCode::Enter);
    assert!(a.prompt.is_none());

    // The first Esc clears the filter, the second leaves the view.
    press(&mut a, KeyCode::Esc);
    assert_eq!(text_view(&a).filter, "");
    assert_eq!(a.stack.len(), 1);
    press(&mut a, KeyCode::Esc);
    assert!(a.stack.is_empty());
    assert!(!a.quit);
}

#[test]
fn q_leaves_a_view_but_quits_a_log_started_from_the_command_line() {
    let mut a = app();
    a.stack.push(Sub::Text(log_view("adhoc-a")));
    press(&mut a, KeyCode::Char('q'));
    assert!(a.stack.is_empty() && !a.quit);

    let mut a = app();
    a.logs_start = true;
    a.plain = true;
    a.stack.push(Sub::Text(log_view("adhoc-a")));
    press(&mut a, KeyCode::Char('q'));
    assert!(a.quit);

    // Esc there goes on to the rest of the TUI, with its chrome.
    let mut a = app();
    a.logs_start = true;
    a.plain = true;
    a.stack.push(Sub::Text(log_view("adhoc-a")));
    press(&mut a, KeyCode::Esc);
    assert!(a.stack.is_empty() && !a.quit && !a.logs_start && !a.plain);
}

#[test]
fn text_view_w_jumps_to_the_worker_list() {
    let mut a = app();
    a.stack.push(jobs_view(&[]));
    a.stack.push(Sub::Text(log_view("adhoc-a")));
    press(&mut a, KeyCode::Char('W'));
    assert!(a.stack.is_empty());
}

#[test]
fn jobs_view_selects_rows_and_goes_back() {
    let mut a = app();
    a.stack.push(jobs_view(&[
        ["adhoc-a", "job-1", "running", "10:00", "build"],
        ["adhoc-a", "job-2", "running", "10:05", "test"],
        ["adhoc-c", "job-3", "registered", "10:09", "docs"],
    ]));
    press(&mut a, KeyCode::Char('j'));
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::Down);
    assert_eq!(jobs_selected(&a), Some(2));
    press(&mut a, KeyCode::Char('g'));
    assert_eq!(jobs_selected(&a), Some(0));
    press(&mut a, KeyCode::Char('G'));
    assert_eq!(jobs_selected(&a), Some(2));
    press(&mut a, KeyCode::Char('k'));
    assert_eq!(jobs_selected(&a), Some(1));

    // The row's worker is the target of `s` and of the start prompt.
    press(&mut a, KeyCode::Char('s'));
    assert_eq!(a.suspend.take(), Some(s(&["ssh", "adhoc-a"])));
    press(&mut a, KeyCode::Char('c'));
    assert!(
        matches!(a.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::Start(w)) if w == "adhoc-a")
    );
    press(&mut a, KeyCode::Esc);

    press(&mut a, KeyCode::Esc);
    assert!(a.stack.is_empty(), "Esc goes back to the workers");
}

#[test]
fn start_job_asks_for_the_command_then_the_topic() {
    let mut a = app();
    a.stack
        .push(jobs_view(&[["adhoc-a", "job-1", "running", "10:00", ""]]));
    press(&mut a, KeyCode::Char('c'));
    // An empty command does not go on.
    press(&mut a, KeyCode::Enter);
    assert!(a.prompt.is_none());

    press(&mut a, KeyCode::Char('c'));
    type_text(&mut a, "make -j4");
    press(&mut a, KeyCode::Enter);
    let prompt = a.prompt.as_ref().expect("the topic prompt");
    assert!(
        matches!(&prompt.kind, PromptKind::StartTopic(w, command) if w == "adhoc-a" && command == "make -j4")
    );
    assert_eq!(prompt.input, "");
    press(&mut a, KeyCode::Esc);
    assert!(a.prompt.is_none());
}

#[test]
fn profiles_view_selects_rows_and_opens_the_create_form() {
    let mut a = app();
    a.stack.push(Sub::Profiles(Profiles {
        rows: vec![
            json!({"name": "standard", "default": true}),
            json!({"name": "big"}),
        ],
        state: TableState::default().with_selected(Some(0)),
        request: 1,
        error: None,
    }));
    let selected = |a: &App| match a.stack.last() {
        Some(Sub::Profiles(p)) => p.state.selected(),
        _ => None,
    };
    press(&mut a, KeyCode::Char('j'));
    press(&mut a, KeyCode::Char('j'));
    assert_eq!(selected(&a), Some(1));
    press(&mut a, KeyCode::Char('g'));
    assert_eq!(selected(&a), Some(0));
    press(&mut a, KeyCode::End);
    assert_eq!(selected(&a), Some(1));

    press(&mut a, KeyCode::Char('c'));
    assert!(a.create_worker.is_some());
    // The form takes the keys; Esc closes it without leaving the view.
    press(&mut a, KeyCode::Esc);
    assert!(a.create_worker.is_none());
    assert_eq!(a.stack.len(), 1);

    press(&mut a, KeyCode::Char('q'));
    assert!(a.stack.is_empty());
}

#[test]
fn an_unbound_key_changes_nothing() {
    let mut a = app();
    press(&mut a, KeyCode::Char('z'));
    press(&mut a, KeyCode::Tab);
    assert_eq!(selected(&a), Some("adhoc-a"));
    assert!(a.prompt.is_none() && a.confirm.is_none() && a.stack.is_empty() && !a.quit);
}

#[test]
fn left_goes_back_and_right_acts_like_enter() {
    let mut a = app();
    a.stack.push(jobs_view(&[]));
    a.stack.push(Sub::Text(log_view("adhoc-a")));
    press(&mut a, KeyCode::Left);
    assert_eq!(a.stack.len(), 1, "Left leaves the log");
    press(&mut a, KeyCode::Left);
    assert!(a.stack.is_empty(), "Left leaves the jobs");
    press(&mut a, KeyCode::Left);
    assert!(
        a.stack.is_empty() && !a.quit,
        "Left in workers changes nothing"
    );

    // Right opens the selection like Enter, which asks for a worker here.
    a.set_workers(&[]);
    press(&mut a, KeyCode::Right);
    assert_eq!(flash(&a), "no worker selected");
}
