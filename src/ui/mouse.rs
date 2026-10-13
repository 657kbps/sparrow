use super::{App, Command, Screen};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::mpsc;

pub fn handle(app: &mut App, mouse: MouseEvent, commands: &mpsc::Sender<Command>) {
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
        super::tasks::mouse(app, mouse);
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
        MouseEventKind::Down(MouseButton::Left) => app.selection.start(position),
        MouseEventKind::Drag(MouseButton::Left) => app.selection.drag(position),
        MouseEventKind::Up(MouseButton::Left) => {
            let dragged = app.selection.is_dragging();
            app.clipboard = app.selection.finish(position);
            if !dragged
                && !over_menu
                && app.clipboard.is_none()
                && matches!(app.screen, Screen::Conversation)
            {
                if app.path_area.contains(position)
                    && position.x < app.path_area.x.saturating_add(app.path_text_width)
                {
                    // A plain click copies the whole path, not only its visible window.
                    app.clipboard = Some(app.full_path());
                } else {
                    app.cache.toggle_expansion(position);
                }
            }
        }
        _ => {}
    }
    // One physical wheel movement may produce several terminal reports. Like pi's
    // fullscreen viewport, move one line per report without multiplying or accelerating.
    let delta: i16 = match mouse.kind {
        MouseEventKind::ScrollUp => 1,
        MouseEventKind::ScrollDown => -1,
        _ => 0,
    };
    if delta == 0 {
        return;
    }
    app.selection.clear();
    if over_menu {
        return;
    }
    if app.path_area.contains(position) {
        // Over the path the wheel moves sideways: up reveals the left, down returns to
        // the leaf, and each report moves one column like the message viewport.
        app.path_scroll = app
            .path_scroll
            .saturating_add_signed(delta.into())
            .min(app.path_limit);
        return;
    }
    if app.state.permission_request.is_some() && !app.permission.pending {
        if app.permission.area.contains(position) {
            app.permission.scroll = app.permission.scroll.saturating_add_signed(-delta);
        } else if app.message_area.contains(position) {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_add_signed(delta.into());
        }
        return;
    }
    match &mut app.screen {
        Screen::Conversation if app.message_area.contains(position) => {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_add_signed(delta.into());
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
