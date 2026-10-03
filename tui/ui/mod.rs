pub(super) const HORIZONTAL_PADDING: u16 = 2;

mod app;
#[cfg(test)]
mod app_test;
mod clipboard;
mod commands;
#[cfg(test)]
mod diagnostic_test;
mod display;
#[cfg(test)]
mod half_padding_test;
mod input;
#[cfg(test)]
mod interaction_test;
mod keyboard;
mod markdown;
mod mcp;
#[cfg(test)]
mod mcp_test;
mod message;
mod message_layout;
mod message_view;
mod mouse;
mod overlays;
#[cfg(test)]
mod panel_test;
mod permission;
#[cfg(test)]
mod permission_test;
mod render;
#[cfg(test)]
mod render_test;
mod selection;
mod terminal;
#[cfg(test)]
mod terminal_test;
mod theme;
mod thinking;
#[cfg(test)]
mod thinking_layout_test;
mod transcript;

pub(crate) use app::{App, Screen};
pub(crate) use commands::{Action, Command, Update};
pub(crate) use terminal::run;
