//! Mouse input: clicks, double clicks and the wheel.

use super::*;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;

impl App {
    pub(super) fn mouse(&mut self, event: MouseEvent) {
        if event.kind == MouseEventKind::Up(MouseButton::Left) {
            self.log_drag = None;
            return;
        }
        if self.help
            || self.prompt.is_some()
            || self.create_worker.is_some()
            || self.confirm.is_some()
        {
            return;
        }
        let point = Position::new(event.column, event.row);
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && self
                .mouse_profile_create
                .is_some_and(|area| area.contains(point))
        {
            self.create_from_selected_profile();
            return;
        }
        if let Some(divider) = &self.log_divider {
            if event.kind == MouseEventKind::Down(MouseButton::Left)
                && divider.border.contains(point)
            {
                self.log_drag = Some(divider.direction);
                return;
            }
            if event.kind == MouseEventKind::Drag(MouseButton::Left)
                && self.log_drag == Some(divider.direction)
            {
                match divider.direction {
                    Direction::Horizontal => {
                        self.log_width = Some(crate::tui::ui::log_size(
                            divider.area.width,
                            divider.area.right().saturating_sub(event.column),
                            divider.direction,
                        ));
                    }
                    Direction::Vertical => {
                        self.log_height = Some(crate::tui::ui::log_size(
                            divider.area.height,
                            divider.area.bottom().saturating_sub(event.row),
                            divider.direction,
                        ));
                    }
                }
                return;
            }
        }

        let delta = match event.kind {
            MouseEventKind::ScrollUp => -3,
            MouseEventKind::ScrollDown => 3,
            MouseEventKind::Down(MouseButton::Left) => 0,
            _ => return,
        };
        if self.mouse_text.is_some_and(|area| area.contains(point)) {
            let view = match self.stack.last_mut() {
                Some(Sub::Text(view)) => Some(view),
                None => self.preview.as_mut().map(|(_, view)| view),
                Some(Sub::Jobs(_) | Sub::Profiles(_)) => None,
            };
            if delta != 0
                && let Some(view) = view
            {
                view.scroll(delta);
            }
        } else if let Some(area) = self.mouse_table.filter(|area| area.contains(point)) {
            let offset = usize::from(event.row - area.y);
            let worker_count = self.visible().len();
            let (state, count) = match self.stack.last_mut() {
                Some(Sub::Jobs(jobs)) => (&mut jobs.state, jobs.rows.len()),
                Some(Sub::Profiles(profiles)) => (&mut profiles.state, profiles.rows.len()),
                None => (&mut self.table, worker_count),
                Some(Sub::Text(_)) => return,
            };
            if count == 0 {
                return;
            }
            let index = if delta == 0 {
                state.offset() + offset
            } else {
                state
                    .selected()
                    .unwrap_or(0)
                    .saturating_add_signed(delta)
                    .min(count - 1)
            };
            if index < count {
                state.select(Some(index));
                if delta == 0 {
                    self.click_row(index);
                }
            }
        }
    }

    /// A second click on the same row acts like Enter.
    pub(super) fn click_row(&mut self, index: usize) {
        let depth = self.stack.len();
        let double = self
            .last_click
            .take()
            .is_some_and(|(d, row, at)| d == depth && row == index && at.elapsed() <= DOUBLE_CLICK);
        if double {
            self.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        } else {
            self.last_click = Some((depth, index, Instant::now()));
        }
    }
}
