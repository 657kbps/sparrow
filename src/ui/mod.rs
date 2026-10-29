pub(super) const HORIZONTAL_PADDING: u16 = 2;

mod app;
#[cfg(test)]
mod app_test;
mod candidate_menu;
mod clipboard;
mod commands;
mod compaction;
mod confirm;
#[cfg(test)]
mod confirm_test;
#[cfg(test)]
mod diagnostic_test;
mod display;
#[cfg(test)]
mod editor_scroll_test;
#[cfg(test)]
mod file_tool_test;
mod git;
#[cfg(test)]
mod half_padding_test;
mod help;
#[cfg(test)]
mod help_test;
mod input;
mod input_history;
#[cfg(test)]
mod interaction_test;
mod keyboard;
#[cfg(test)]
mod keyboard_test;
mod login;
mod logo;
mod markdown;
mod markdown_emphasis;
mod mcp;
#[cfg(test)]
mod mcp_test;
mod mention;
#[cfg(test)]
mod mention_test;
mod message;
mod message_layout;
mod message_queue;
#[cfg(test)]
mod message_queue_test;
mod message_view;
mod mouse;
mod overlays;
mod paging;
#[cfg(test)]
mod panel_test;
mod paste;
mod pastes;
#[cfg(test)]
mod path_test;
#[cfg(test)]
mod pending_message_test;
mod permission;
#[cfg(test)]
mod permission_test;
mod render;
#[cfg(test)]
pub(crate) mod render_test;
mod rewind;
#[cfg(test)]
mod rewind_test;
mod selection;
pub(crate) mod setup;
mod slash;
#[cfg(test)]
mod slash_test;
mod source_map;
mod tasks;
mod terminal;
mod terminal_integration;
#[cfg(test)]
mod terminal_integration_test;
mod terminal_modes;
mod terminal_responses;
#[cfg(test)]
mod terminal_test;
mod theme;
mod thinking;
#[cfg(test)]
mod thinking_layout_test;
mod tool;
#[cfg(test)]
mod tool_layout_test;
mod transcript;
mod working;

const SCROLL_LINES: u16 = 6;

pub(crate) use app::{App, Screen};
pub(crate) use commands::{Action, Command, Update};
pub(crate) use paste::{
    CLIPBOARD_HELPER_ARG, Paste as ClipboardPaste, read as read_clipboard, run_clipboard_helper,
};
pub(crate) use terminal::run;
pub(crate) use terminal_modes::disable_bracketed_paste;
