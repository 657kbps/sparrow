use super::{App, Command, Screen};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::mpsc;

/// Rows one wheel report moves the message viewport.
///
/// A Windows terminal reports a whole wheel notch as a single report: ConPTY turns the
/// notch into one `MOUSE_WHEELED` record and crossterm keeps no delta, so one line per
/// notch would take several times as many notches as a terminal that splits a notch into
/// several reports. Windows Terminal hosting WSL relays the same single report and marks
/// its sessions with `WT_SESSION`. Other platforms keep the one-line step, where a report
/// can be a fraction of a notch. Lists and the path row step once per report everywhere.
pub(super) fn wheel_lines() -> i16 {
    wheel_step(cfg!(windows), std::env::var_os("WT_SESSION").is_some())
}

fn wheel_step(windows: bool, windows_terminal: bool) -> i16 {
    if windows || windows_terminal { 3 } else { 1 }
}

/// Shared drag-to-copy gesture, including the snapshot kept during a drag.
fn select(app: &mut App, mouse: MouseEvent) {
    let position = (mouse.column, mouse.row).into();
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => app.selection.start(position),
        MouseEventKind::Drag(MouseButton::Left) => app.selection.drag(position),
        MouseEventKind::Up(MouseButton::Left) => {
            app.clipboard = app.selection.finish(position);
        }
        _ => {}
    }
}

pub fn handle(app: &mut App, mouse: MouseEvent, commands: &mpsc::Sender<Command>) {
    // Login is modal: reuse text selection without activating covered hit targets.
    if app.login.is_some() {
        select(app, mouse);
        return;
    }
    if app.worktree_creation().is_some() {
        return;
    }
    // The delete confirmation is modal: the wheel must not move the selection
    // behind it and clicks stay reserved for the keyboard dialog.
    if app.confirm.is_some() && matches!(app.screen, Screen::Sessions { .. }) {
        return;
    }
    let position = (mouse.column, mouse.row).into();
    let over_menu = super::render::menu_popup(app).contains(position);
    if over_menu && app.queue.expanded {
        app.selection.clear();
        super::tasks::mouse(app, mouse, commands);
        return;
    }
    // The popup is a layer above the working band: a click on the covered band row
    // belongs to the popup, not to the hidden hit target underneath it. The queue
    // list never needs that test: it only exists inside the popup.
    if !over_menu
        && matches!(app.screen, Screen::Conversation)
        && app.queue.heading_area.contains(position)
    {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                app.selection.clear();
                return;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                app.selection.clear();
                app.toggle_queue(commands);
                return;
            }
            MouseEventKind::ScrollUp if app.queue.expanded => {
                app.queue.select(-1);
                return;
            }
            MouseEventKind::ScrollDown if app.queue.expanded => {
                app.queue.select(1);
                return;
            }
            _ => {}
        }
    }
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) if over_menu => app.selection.clear(),
        MouseEventKind::Up(MouseButton::Left) => {
            let dragged = app.selection.is_dragging();
            select(app, mouse);
            if !dragged
                && !over_menu
                && app.clipboard.is_none()
                && matches!(app.screen, Screen::Conversation)
            {
                if app.path_area.contains(position)
                    && position.x < app.path_area.x.saturating_add(app.path_text_width)
                {
                    // Each label copies its full value, not its visible window
                    // or the branch's surrounding parentheses.
                    app.clipboard = if app.branch_area.contains(position) {
                        app.git_branch.clone()
                    } else {
                        Some(app.full_path())
                    };
                } else {
                    app.cache.toggle_expansion(position);
                }
            }
        }
        _ => select(app, mouse),
    }
    // One physical wheel movement may produce several terminal reports. Move
    // the step per report without multiplying or accelerating:
    // one row, except where a whole notch arrives as a single report (see `wheel_lines`).
    let delta: i16 = match mouse.kind {
        MouseEventKind::ScrollUp => 1,
        MouseEventKind::ScrollDown => -1,
        _ => 0,
    };
    if delta == 0 {
        return;
    }
    let lines = isize::from(delta) * isize::from(wheel_lines());
    app.selection.clear();
    if over_menu {
        return;
    }
    if app.path_area.contains(position) {
        // Over the path the wheel moves sideways: up reveals the left, down returns to
        // the leaf, and each report moves one column. The row is a label, not text to
        // page, so the message viewport's step does not apply.
        app.path_scroll = app
            .path_scroll
            .saturating_add_signed(isize::from(delta))
            .min(app.path_limit);
        return;
    }
    if app.state.permission_request.is_some() && !app.permission.pending {
        if app.permission.area.contains(position) {
            app.permission.scroll = app.permission.scroll.saturating_add_signed(-delta);
        } else if app.message_area.contains(position) {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_add_signed(lines);
        }
        return;
    }
    match &mut app.screen {
        Screen::Conversation if app.message_area.contains(position) => {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_add_signed(lines);
        }
        Screen::Mcp {
            selected,
            follow,
            reveal,
            ..
        } => {
            *selected = selected
                .saturating_add_signed(if delta > 0 { -1 } else { 1 })
                .min(app.state.mcp_servers.len().saturating_sub(1));
            *follow = true;
            *reveal = true;
        }
        Screen::Sessions {
            entries, selected, ..
        } => {
            *selected = selected
                .saturating_add_signed(if delta > 0 { -1 } else { 1 })
                .min(entries.len().saturating_sub(1))
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_windows_wheel_notch_moves_three_rows_and_other_terminals_one() {
        assert_eq!(wheel_step(true, false), 3);
        assert_eq!(wheel_step(false, true), 3);
        assert_eq!(wheel_step(false, false), 1);
    }
}
