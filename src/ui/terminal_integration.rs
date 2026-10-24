use std::{
    borrow::Cow,
    io::{self, Write},
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::{Command, event::Event, terminal::SetTitle};

use crate::protocol::{AgentState, ItemKind, PermissionRequest};

// Leave room for titles, metadata, base64 expansion and tmux wrapping below 2 KiB.
const MAX_BODY_BYTES: usize = 1024;
// Ghostty 1.3.1 copies only 255 raw bytes, potentially splitting a UTF-8 character.
const MAX_GHOSTTY_BODY_BYTES: usize = 255;
const MAX_INPUT_BYTES: usize = 16 * 1024;
// OSC has no acknowledgement. A successful write only reaches the TTY, not
// necessarily the host terminal (for example, through WSL/ConPTY). Periodically
// reassert the title so a missed update or another writer cannot leave it stale.
const TITLE_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Notification {
    title: &'static str,
    body: String,
}

impl Notification {
    pub fn completed(state: &AgentState) -> Self {
        if let Some(item) = state.items.last()
            && item.kind == ItemKind::Notice
            && item.status.as_deref() == Some("compacted")
        {
            return Self::new("Complete", [item.text.as_str()]);
        }
        // Only the final reply, not previous turns, thinking or tool output.
        let start = state
            .items
            .iter()
            .rposition(|item| {
                matches!(
                    item.kind,
                    ItemKind::User | ItemKind::ToolCall | ItemKind::ToolResult
                )
            })
            .map_or(0, |index| index + 1);
        Self::new(
            "Complete",
            state.items[start..]
                .iter()
                .filter(|item| item.kind == ItemKind::Assistant)
                .map(|item| item.text.as_str()),
        )
    }

    pub fn error(error: &str) -> Self {
        Self::new("An error occurred", [error])
    }

    pub fn permission(request: &PermissionRequest) -> Self {
        // Prefer the command for the current permission surface, not a different
        // command in the same shell script. Other tools show their input.
        if let Some(command) = request
            .command
            .as_deref()
            .or(request.full_command.as_deref())
        {
            return Self::new("Permission required", [command]);
        }
        if request.tool == "bash" || request.tool == "pwsh" {
            let parsed = serde_json::from_str::<serde_json::Value>(&request.input).ok();
            if let Some(command) = parsed
                .as_ref()
                .and_then(|input| input.get("command"))
                .and_then(|value| value.as_str())
            {
                return Self::new("Permission required", [command]);
            }
            return Self::new("Permission required", [request.input.as_str()]);
        }
        Self::new(
            "Permission required",
            [request.tool.as_str(), request.input.as_str()],
        )
    }

    fn new<'a>(title: &'static str, parts: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            title,
            body: preview(parts, true),
        }
    }
}

fn preview<'a>(parts: impl IntoIterator<Item = &'a str>, escape_semicolons: bool) -> String {
    let mut preview = Preview {
        escape_semicolons,
        ..Preview::default()
    };
    let mut remaining = MAX_INPUT_BYTES;
    for part in parts {
        preview.space = !preview.text.is_empty();
        let length = part.len().min(remaining);
        // vte removes complete ANSI/OSC/DCS sequences, not just the ESC byte.
        // Its UTF-8 parser also safely handles an input limit inside a character.
        vte::Parser::new().advance(&mut preview, &part.as_bytes()[..length]);
        remaining -= length;
        if length < part.len() {
            preview.truncated = true;
        }
        if preview.truncated {
            break;
        }
    }
    if preview.truncated {
        while preview.text.len() + '…'.len_utf8() > MAX_BODY_BYTES {
            preview.text.pop();
        }
        preview.text.truncate(preview.text.trim_end().len());
        preview.text.push('…');
    }
    preview.text
}

#[derive(Default)]
struct Preview {
    text: String,
    space: bool,
    truncated: bool,
    escape_semicolons: bool,
}

impl vte::Perform for Preview {
    fn print(&mut self, character: char) {
        if self.truncated {
            return;
        }
        if character.is_whitespace() {
            self.space = !self.text.is_empty();
            return;
        }
        // Remove C0/C1 and invisible bidi overrides that can conceal notification content.
        if character.is_control()
            || matches!(character,
            '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' |
            '\u{202a}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        {
            return;
        }
        // OSC 777 uses semicolons as field separators, including inside the body.
        let character = if self.escape_semicolons && character == ';' {
            '；'
        } else {
            character
        };
        if self.text.len() + usize::from(self.space) + character.len_utf8() > MAX_BODY_BYTES {
            self.truncated = true;
            return;
        }
        if self.space {
            self.text.push(' ');
            self.space = false;
        }
        self.text.push(character);
    }

    fn execute(&mut self, byte: u8) {
        if matches!(byte, b'\n' | b'\r' | b'\t' | 0x0b | 0x0c) {
            self.space = !self.text.is_empty();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protocol {
    Kitty,
    Osc9,
    Ghostty,
    Osc777,
}

impl Protocol {
    fn detect(program: &str, term: &str, kitty_window: bool, wt_session: bool) -> Self {
        if program == "kitty" || term == "xterm-kitty" || kitty_window {
            Self::Kitty
        } else if program == "ghostty" || term == "xterm-ghostty" {
            Self::Ghostty
        } else if matches!(program, "WezTerm" | "iTerm.app") {
            // An inherited WT_SESSION must not override the current terminal.
            Self::Osc9
        } else if program == "Windows_Terminal"
            || wt_session
            || term.contains("foot")
            || term.contains("rxvt")
        {
            // Windows Terminal uses OSC 777, gated by compatibility.allowOSC777.
            Self::Osc777
        } else {
            // iTerm2, WezTerm and other OSC 9 implementations; unsupported terminals ignore it.
            Self::Osc9
        }
    }

    fn notification(self, notification: &Notification) -> String {
        let Notification { title, body } = notification;
        match self {
            // Focus only: do not request activation reports that could become editor input.
            // Base64 protects arbitrary reply text from OSC 99 payload interpretation.
            Self::Kitty => format!(
                "\x1b]99;i=sparrow:d=0:a=focus;{title}\x1b\\\x1b]99;i=sparrow:p=body:e=1;{}\x1b\\",
                STANDARD.encode(body)
            ),
            Self::Osc9 if body.is_empty() => format!("\x1b]9;{title}\x1b\\"),
            Self::Osc9 => format!("\x1b]9;{title}: {body}\x1b\\"),
            Self::Ghostty | Self::Osc777 => {
                let body = if self == Self::Ghostty {
                    limited_body(body, MAX_GHOSTTY_BODY_BYTES)
                } else {
                    Cow::Borrowed(body.as_str())
                };
                format!("\x1b]777;notify;{title};{body}\x1b\\")
            }
        }
    }
}

fn limited_body(body: &str, max_bytes: usize) -> Cow<'_, str> {
    if body.len() <= max_bytes {
        return Cow::Borrowed(body);
    }
    let mut end = max_bytes - '…'.len_utf8();
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    Cow::Owned(format!("{}…", body[..end].trim_end()))
}

/// Send through the TTY so the terminal owns native notification delivery and
/// click activation, including when Sparrow runs inside WSL, SSH or tmux.
pub(super) struct Integration {
    protocol: Protocol,
    tmux: bool,
    title_saved: bool,
    current_title: Option<String>,
    last_title_write: Option<Instant>,
    focused: bool,
}

impl Integration {
    pub fn new() -> Self {
        Self {
            protocol: Protocol::detect(
                &std::env::var("TERM_PROGRAM").unwrap_or_default(),
                &std::env::var("TERM").unwrap_or_default(),
                std::env::var_os("KITTY_WINDOW_ID").is_some(),
                std::env::var_os("WT_SESSION").is_some(),
            ),
            tmux: std::env::var_os("TMUX").is_some(),
            title_saved: false,
            current_title: None,
            last_title_write: None,
            // Until the terminal reports otherwise, avoid foreground/startup notifications.
            focused: true,
        }
    }

    pub fn handle_focus(&mut self, event: &Event) {
        match event {
            Event::FocusGained => {
                if !self.focused {
                    // A host can restore or replace its title while unfocused.
                    self.last_title_write = None;
                }
                self.focused = true;
            }
            Event::FocusLost => self.focused = false,
            _ => {}
        }
    }

    pub fn set_title(&mut self, output: &mut impl Write, session_title: &str) -> io::Result<()> {
        self.set_title_at(output, session_title, Instant::now())
    }

    fn set_title_at(
        &mut self,
        output: &mut impl Write,
        session_title: &str,
        now: Instant,
    ) -> io::Result<()> {
        let session_title = preview([session_title], false);
        let title = if session_title.is_empty() {
            "Sparrow".into()
        } else {
            format!("Sparrow - {session_title}")
        };
        let unchanged = self.current_title.as_ref() == Some(&title);
        if unchanged
            && self
                .last_title_write
                .is_some_and(|last| now.duration_since(last) < TITLE_REFRESH_INTERVAL)
        {
            return Ok(());
        }
        // Save the original only once, not on each session switch or title update.
        if !self.title_saved {
            write_sequence(output, "\x1b[22;0t", self.tmux)?;
            self.title_saved = true;
        }
        let mut sequence = String::new();
        SetTitle(&title)
            .write_ansi(&mut sequence)
            .map_err(io::Error::other)?;
        write_sequence(output, &sequence, self.tmux)?;
        crate::logging::log(
            crate::logging::Level::Debug,
            "Terminal title written",
            serde_json::json!({"titleBytes": title.len(), "refresh": unchanged}),
        );
        self.current_title = Some(title);
        self.last_title_write = Some(now);
        Ok(())
    }

    pub fn restore_title(&mut self, output: &mut impl Write) -> io::Result<()> {
        if self.title_saved {
            self.title_saved = false;
            self.current_title = None;
            self.last_title_write = None;
            write_sequence(output, "\x1b[23;0t", self.tmux)?;
        }
        Ok(())
    }

    pub fn notify(&self, output: &mut impl Write, notification: &Notification) -> io::Result<()> {
        if self.focused {
            // Drop, do not defer: switching tabs later must not replay old notifications.
            return Ok(());
        }
        write_sequence(output, &self.protocol.notification(notification), self.tmux)
    }
}

fn write_sequence(output: &mut impl Write, sequence: &str, tmux: bool) -> io::Result<()> {
    if tmux {
        // Same passthrough convention as OSC 52 and palette queries.
        let wrapped = format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"));
        output.write_all(wrapped.as_bytes())?;
    } else {
        output.write_all(sequence.as_bytes())?;
    }
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_compaction_completion_does_not_repeat_the_previous_reply() {
        let mut state = crate::ui::render_test::app().state;
        state.items = serde_json::from_value(serde_json::json!([
            {"kind":"user","text":"goal"},
            {"kind":"assistant","text":"previous reply"},
            {"kind":"notice","text":"Context compacted","status":"compacted"}
        ]))
        .unwrap();
        let notification = Notification::completed(&state);
        assert_eq!(notification.title, "Complete");
        assert_eq!(notification.body, "Context compacted");
    }
    #[test]
    fn selects_one_protocol_without_duplicate_notifications() {
        for (program, term, kitty_window, expected) in [
            ("kitty", "xterm-256color", false, Protocol::Kitty),
            ("", "xterm-kitty", false, Protocol::Kitty),
            ("tmux", "tmux-256color", true, Protocol::Kitty),
            ("ghostty", "xterm-256color", false, Protocol::Ghostty),
            ("", "xterm-ghostty", false, Protocol::Ghostty),
            ("", "foot", false, Protocol::Osc777),
            ("iTerm.app", "xterm-256color", false, Protocol::Osc9),
            ("WezTerm", "xterm-256color", false, Protocol::Osc9),
            ("", "xterm-256color", false, Protocol::Osc9),
        ] {
            assert_eq!(
                Protocol::detect(program, term, kitty_window, false),
                expected
            );
        }
    }

    #[test]
    fn windows_terminal_uses_osc777_including_wsl_and_tmux() {
        for (program, term, wt_session) in [
            ("", "xterm-256color", true),
            ("tmux", "tmux-256color", true),
            ("Windows_Terminal", "xterm-256color", false),
        ] {
            let protocol = Protocol::detect(program, term, false, wt_session);
            assert_eq!(protocol, Protocol::Osc777);
            for tmux in [false, true] {
                let mut integration = Integration {
                    protocol,
                    tmux,
                    ..Integration::new()
                };
                integration.handle_focus(&Event::FocusLost);
                let mut output = Vec::new();
                integration
                    .notify(&mut output, &Notification::new("Complete", ["完成"]))
                    .unwrap();
                let sequence = "\x1b]777;notify;Complete;完成\x1b\\";
                let expected = if tmux {
                    format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"))
                } else {
                    sequence.to_owned()
                };
                assert_eq!(output, expected.as_bytes());
            }
        }
    }

    #[test]
    fn inherited_windows_terminal_session_does_not_override_specific_protocols() {
        for (program, term, kitty_window, expected) in [
            ("kitty", "xterm-256color", false, Protocol::Kitty),
            ("tmux", "tmux-256color", true, Protocol::Kitty),
            ("ghostty", "xterm-256color", false, Protocol::Ghostty),
            ("WezTerm", "xterm-256color", false, Protocol::Osc9),
            ("iTerm.app", "xterm-256color", false, Protocol::Osc9),
        ] {
            assert_eq!(
                Protocol::detect(program, term, kitty_window, true),
                expected
            );
        }
    }

    #[test]
    fn notification_sequences_have_short_titles_dynamic_bodies_and_no_input_reports() {
        assert_eq!(
            Protocol::Kitty.notification(&Notification::new("Complete", ["Done"])),
            "\x1b]99;i=sparrow:d=0:a=focus;Complete\x1b\\\x1b]99;i=sparrow:p=body:e=1;RG9uZQ==\x1b\\"
        );
        assert_eq!(
            Protocol::Osc9.notification(&Notification::error("Connection lost")),
            "\x1b]9;An error occurred: Connection lost\x1b\\"
        );
        assert_eq!(
            Protocol::Osc777
                .notification(&Notification::new("Permission required", ["git status"])),
            "\x1b]777;notify;Permission required;git status\x1b\\"
        );
    }

    #[test]
    fn strips_terminal_sequences_controls_and_bidi_and_normalizes_whitespace() {
        let notification = Notification::error(
            " \x1b[31mHello\x1b[0m\n\t世界; \x1b]9;injected\x07END\x00\x07\u{009c}\u{202e}!\x1bPignored\x1b\\ ",
        );
        assert_eq!(notification.body, "Hello 世界； END!");
        assert_eq!(Notification::error("  \r\n\t ").body, "");
        assert_eq!(Notification::error("a\r\nb\tc").body, "a b c");
        assert_eq!(Notification::error("👩‍💻 café").body, "👩‍💻 café");
    }

    #[test]
    fn limits_utf8_body_and_encoded_tmux_output_and_marks_truncation() {
        for source in ["a".repeat(100_000), "中文👩‍💻;".repeat(100_000)] {
            let notification = Notification::error(&source);
            assert!(notification.body.len() <= MAX_BODY_BYTES);
            assert!(notification.body.ends_with('…'));
            for protocol in [
                Protocol::Kitty,
                Protocol::Osc9,
                Protocol::Ghostty,
                Protocol::Osc777,
            ] {
                let sequence = protocol.notification(&notification);
                for tmux in [false, true] {
                    let mut output = Vec::new();
                    write_sequence(&mut output, &sequence, tmux).unwrap();
                    assert!(output.len() < 2048);
                    assert!(std::str::from_utf8(&output).is_ok());
                }
            }
        }
        let exact = Notification::error(&"a".repeat(MAX_BODY_BYTES));
        assert_eq!(exact.body.len(), MAX_BODY_BYTES);
        assert!(!exact.body.ends_with('…'));
        assert_eq!(
            Notification::error(&"a".repeat(MAX_BODY_BYTES + 1))
                .body
                .len(),
            MAX_BODY_BYTES
        );
        let invisible = Notification::error(&"\x1b[0m".repeat(100_000));
        assert_eq!(invisible.body, "…");
    }

    #[test]
    fn dynamic_content_cannot_inject_extra_osc_fields_or_terminal_commands() {
        #[derive(Default)]
        struct Capture {
            osc: Vec<Vec<String>>,
            printed: String,
            controls: Vec<u8>,
            csi: usize,
        }
        impl vte::Perform for Capture {
            fn print(&mut self, character: char) {
                self.printed.push(character);
            }
            fn execute(&mut self, byte: u8) {
                self.controls.push(byte);
            }
            fn csi_dispatch(&mut self, _: &vte::Params, _: &[u8], _: bool, _: char) {
                self.csi += 1;
            }
            fn osc_dispatch(&mut self, params: &[&[u8]], _: bool) {
                self.osc.push(
                    params
                        .iter()
                        .map(|value| String::from_utf8(value.to_vec()).unwrap())
                        .collect(),
                );
            }
        }
        let notification = Notification::error(
            "detail;\x1b]0;Injected\x07\x1b[?1049l\u{009d}9;attack\u{009c} visible",
        );
        for protocol in [
            Protocol::Kitty,
            Protocol::Osc9,
            Protocol::Ghostty,
            Protocol::Osc777,
        ] {
            let mut capture = Capture::default();
            vte::Parser::new().advance(
                &mut capture,
                protocol.notification(&notification).as_bytes(),
            );
            assert!(capture.printed.is_empty());
            assert!(capture.controls.is_empty());
            assert_eq!(capture.csi, 0);
            match protocol {
                Protocol::Kitty => {
                    assert_eq!(capture.osc.len(), 2);
                    assert_eq!(capture.osc[0][2], "An error occurred");
                    assert_eq!(capture.osc[1].len(), 3);
                    assert_eq!(
                        STANDARD.decode(&capture.osc[1][2]).unwrap(),
                        notification.body.as_bytes()
                    );
                }
                Protocol::Osc9 => {
                    assert_eq!(capture.osc.len(), 1);
                    assert_eq!(capture.osc[0].len(), 2);
                    assert_eq!(capture.osc[0][0], "9");
                }
                Protocol::Ghostty | Protocol::Osc777 => {
                    assert_eq!(capture.osc.len(), 1);
                    assert_eq!(capture.osc[0].len(), 4);
                    assert_eq!(capture.osc[0][2], "An error occurred");
                    assert_eq!(capture.osc[0][3], notification.body);
                }
            }
        }
    }

    fn osc777_body(sequence: &str) -> &str {
        sequence
            .splitn(4, ';')
            .nth(3)
            .unwrap()
            .strip_suffix("\x1b\\")
            .unwrap()
    }

    #[test]
    fn ghostty_keeps_long_chinese_markdown_valid_when_its_body_buffer_is_255_bytes() {
        // The start of the reported reply: Ghostty's raw 255-byte cut splits a character.
        let reply = r#"完成重命名。现在两个字段的职责和名称如下：

| 字段 | 含义 |
|---|---|
| `defaultThinkingLevel`（string，默认 `"off"`） | 原名 `thinkingLevel`，默认模型（及当前会话）的 thinking 名称 |
| `modelThinkingLevels`（record，`provider/model` → 名称） | 原本次新增的按模型默认值 |"#;
        let notification = Notification::new("Complete", [reply]);
        assert!(std::str::from_utf8(&notification.body.as_bytes()[..255]).is_err());
        let protocol = Protocol::detect("ghostty", "xterm-ghostty", false, false);
        let sequence = protocol.notification(&notification);
        let body = osc777_body(&sequence);
        assert!(body.len() <= 255);
        assert!(body.starts_with("完成重命名。"));
        assert!(body.ends_with('…'));
        assert!(std::str::from_utf8(&body.as_bytes()[..body.len().min(255)]).is_ok());
        // Other OSC 777 terminals keep the original, longer preview.
        assert_eq!(
            osc777_body(&Protocol::Osc777.notification(&notification)),
            notification.body
        );
    }

    #[test]
    fn ghostty_body_limit_handles_exact_limits_and_multibyte_boundaries() {
        let protocol = Protocol::detect("ghostty", "xterm-ghostty", false, false);
        for source in [
            String::new(),
            "Done".into(),
            "a".repeat(254),
            "a".repeat(255),
            "中".repeat(85),
            format!("{}😀", "a".repeat(251)),
        ] {
            let notification = Notification::error(&source);
            assert_eq!(osc777_body(&protocol.notification(&notification)), source);
        }
        for source in [
            "a".repeat(256),
            "中".repeat(86),
            format!("{}中", "a".repeat(253)),
            format!("{}😀", "a".repeat(252)),
            format!("{} 世界", "a".repeat(251)),
            "中文👩‍💻;".repeat(1000),
        ] {
            let notification = Notification::error(&source);
            let sequence = protocol.notification(&notification);
            let body = osc777_body(&sequence);
            assert!(body.len() <= 255);
            assert!(body.ends_with('…'));
            let prefix = body.strip_suffix('…').unwrap();
            assert!(!prefix.ends_with(' '));
            assert!(notification.body.starts_with(prefix));
            for tmux in [false, true] {
                let mut output = Vec::new();
                write_sequence(&mut output, &sequence, tmux).unwrap();
                assert!(std::str::from_utf8(&output).is_ok());
                assert!(output.len() < 2048);
            }
        }
    }

    #[test]
    fn empty_body_still_finishes_a_valid_notification() {
        let notification = Notification::new("Complete", [""]);
        assert_eq!(
            Protocol::Osc9.notification(&notification),
            "\x1b]9;Complete\x1b\\"
        );
        assert_eq!(
            Protocol::Osc777.notification(&notification),
            "\x1b]777;notify;Complete;\x1b\\"
        );
        assert!(
            Protocol::Kitty
                .notification(&notification)
                .ends_with("p=body:e=1;\x1b\\")
        );
    }

    #[test]
    fn permission_previews_prefer_current_command_then_full_command_and_json_input() {
        let mut request: PermissionRequest = serde_json::from_value(serde_json::json!({
            "id": "first", "tool": "bash", "input": "{\"command\":\"git status\"}", "rules": [],
            "command": "git diff", "fullCommand": "git diff && git status"
        }))
        .unwrap();
        assert_eq!(Notification::permission(&request).body, "git diff");
        request.command = None;
        assert_eq!(
            Notification::permission(&request).body,
            "git diff && git status"
        );
        request.full_command = None;
        assert_eq!(Notification::permission(&request).body, "git status");
        request.input = "raw command".into();
        assert_eq!(Notification::permission(&request).body, "raw command");
        request.tool = "write".into();
        request.input = "{\"path\":\"src/main.rs\"}".into();
        assert_eq!(
            Notification::permission(&request).body,
            "write {\"path\":\"src/main.rs\"}"
        );
    }

    #[test]
    fn wraps_complete_sequences_for_tmux_and_preserves_plain_output() {
        let sequence = "\x1b]9;Sparrow\x1b\\";
        let mut output = Vec::new();
        write_sequence(&mut output, sequence, false).unwrap();
        assert_eq!(output, sequence.as_bytes());
        output.clear();
        write_sequence(&mut output, sequence, true).unwrap();
        assert_eq!(output, b"\x1bPtmux;\x1b\x1b]9;Sparrow\x1b\x1b\\\x1b\\");
    }

    #[test]
    fn title_is_saved_set_and_restored_exactly_once() {
        let mut integration = Integration {
            protocol: Protocol::Osc9,
            tmux: false,
            title_saved: false,
            current_title: None,
            last_title_write: None,
            focused: true,
        };
        let mut output = Vec::new();
        integration.restore_title(&mut output).unwrap();
        assert!(output.is_empty());
        integration.set_title(&mut output, "").unwrap();
        integration.restore_title(&mut output).unwrap();
        integration.restore_title(&mut output).unwrap();
        assert_eq!(output, b"\x1b[22;0t\x1b]0;Sparrow\x07\x1b[23;0t");
    }

    #[test]
    fn session_titles_follow_background_updates_and_switches_without_repeated_writes() {
        use crate::ui::{Action, Update, render_test::app};
        let mut app = app();
        app.state.session_title = "New session".into();
        let mut integration = Integration {
            tmux: false,
            ..Integration::new()
        };
        let mut output = Vec::new();
        integration
            .set_title(&mut output, &app.state.session_title)
            .unwrap();
        assert_eq!(output, b"\x1b[22;0t\x1b]0;Sparrow - New session\x07");
        output.clear();

        let mut state = app.state.clone();
        state.session_title = "首条用户消息".into();
        app.update(Update::State(state.clone()));
        integration
            .set_title(&mut output, &app.state.session_title)
            .unwrap();
        assert_eq!(output, "\x1b]0;Sparrow - 首条用户消息\x07".as_bytes());
        output.clear();
        // The title can arrive independently of a prompt or session switch.
        state.session_title = "自动生成的标题".into();
        app.update(Update::State(state.clone()));
        integration
            .set_title(&mut output, &app.state.session_title)
            .unwrap();
        assert_eq!(output, "\x1b]0;Sparrow - 自动生成的标题\x07".as_bytes());
        output.clear();
        for _ in 0..10 {
            integration
                .set_title(&mut output, &app.state.session_title)
                .unwrap();
        }
        assert!(output.is_empty());

        state.session_id = "another-session".into();
        state.session_title = "另一个会话".into();
        app.update(Update::Applied(Action::Session, state));
        integration
            .set_title(&mut output, &app.state.session_title)
            .unwrap();
        assert_eq!(output, "\x1b]0;Sparrow - 另一个会话\x07".as_bytes());
        output.clear();
        integration.restore_title(&mut output).unwrap();
        integration.restore_title(&mut output).unwrap();
        assert_eq!(output, b"\x1b[23;0t");
    }

    #[test]
    fn session_titles_strip_control_sequences_and_bound_unicode_without_changing_semicolons() {
        let mut integration = Integration {
            tmux: false,
            ..Integration::new()
        };
        let mut output = Vec::new();
        integration
            .set_title(
                &mut output,
                " \x1b[31m修复\x1b[0m\n 标题;测试\x07\x1b]52;c;cGF5bG9hZA==\x1b\\\u{202e} ",
            )
            .unwrap();
        assert_eq!(
            output,
            "\x1b[22;0t\x1b]0;Sparrow - 修复 标题;测试\x07".as_bytes()
        );
        output.clear();
        integration.set_title(&mut output, "\r\n\t\x07").unwrap();
        assert_eq!(output, b"\x1b]0;Sparrow\x07");
        output.clear();
        integration
            .set_title(&mut output, &"中".repeat(MAX_INPUT_BYTES))
            .unwrap();
        let title = integration.current_title.as_ref().unwrap();
        assert!(title.starts_with("Sparrow - 中"));
        assert!(title.ends_with('…'));
        assert!(title.len() <= "Sparrow - ".len() + MAX_BODY_BYTES);
        assert_eq!(output, format!("\x1b]0;{title}\x07").as_bytes());
    }

    #[test]
    fn session_titles_use_tmux_passthrough_for_updates_and_restoration() {
        let mut integration = Integration {
            tmux: true,
            ..Integration::new()
        };
        let mut output = Vec::new();
        integration.set_title(&mut output, "first").unwrap();
        output.clear();
        integration.set_title(&mut output, "second").unwrap();
        assert_eq!(output, b"\x1bPtmux;\x1b\x1b]0;Sparrow - second\x07\x1b\\");
        output.clear();
        integration.restore_title(&mut output).unwrap();
        assert_eq!(output, b"\x1bPtmux;\x1b\x1b[23;0t\x1b\\");
    }

    #[test]
    fn unchanged_titles_are_reasserted_at_a_bounded_rate_without_growing_the_title_stack() {
        let mut integration = Integration {
            tmux: false,
            ..Integration::new()
        };
        let now = Instant::now();
        let mut output = Vec::new();
        integration
            .set_title_at(&mut output, "resumed", now)
            .unwrap();
        output.clear();
        integration
            .set_title_at(&mut output, "resumed", now + TITLE_REFRESH_INTERVAL / 2)
            .unwrap();
        assert!(output.is_empty());
        integration
            .set_title_at(&mut output, "resumed", now + TITLE_REFRESH_INTERVAL)
            .unwrap();
        assert_eq!(output, b"\x1b]0;Sparrow - resumed\x07");
        output.clear();

        // Changes must be immediate, not delayed by the periodic refresh.
        let changed = now + TITLE_REFRESH_INTERVAL + Duration::from_millis(1);
        integration
            .set_title_at(&mut output, "New session", changed)
            .unwrap();
        assert_eq!(output, b"\x1b]0;Sparrow - New session\x07");
        output.clear();
        integration
            .set_title_at(
                &mut output,
                "New session",
                changed + TITLE_REFRESH_INTERVAL / 2,
            )
            .unwrap();
        assert!(output.is_empty());
        integration.restore_title(&mut output).unwrap();
        assert_eq!(output, b"\x1b[23;0t");
        assert_eq!(integration.last_title_write, None);
    }

    #[test]
    fn regaining_focus_reasserts_the_title_immediately_through_tmux() {
        let mut integration = Integration {
            tmux: true,
            ..Integration::new()
        };
        let now = Instant::now();
        let mut output = Vec::new();
        integration
            .set_title_at(&mut output, "current", now)
            .unwrap();
        output.clear();
        // Redundant focus reports must not defeat ordinary deduplication.
        integration.handle_focus(&Event::FocusGained);
        integration
            .set_title_at(&mut output, "current", now)
            .unwrap();
        assert!(output.is_empty());
        integration.handle_focus(&Event::FocusLost);
        integration.handle_focus(&Event::FocusGained);
        integration
            .set_title_at(&mut output, "current", now)
            .unwrap();
        assert_eq!(output, b"\x1bPtmux;\x1b\x1b]0;Sparrow - current\x07\x1b\\");
        output.clear();
        integration
            .set_title_at(&mut output, "current", now)
            .unwrap();
        assert!(output.is_empty());
    }

    #[test]
    fn failed_periodic_title_flush_does_not_delay_the_retry() {
        struct FailedFlush;
        impl Write for FailedFlush {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("unavailable"))
            }
        }
        let mut integration = Integration {
            tmux: false,
            ..Integration::new()
        };
        let now = Instant::now();
        let retry = now + TITLE_REFRESH_INTERVAL;
        let mut output = Vec::new();
        integration
            .set_title_at(&mut output, "current", now)
            .unwrap();
        output.clear();
        assert!(
            integration
                .set_title_at(&mut FailedFlush, "current", retry)
                .is_err()
        );
        assert_eq!(integration.last_title_write, Some(now));
        integration
            .set_title_at(&mut output, "current", retry)
            .unwrap();
        assert_eq!(output, b"\x1b]0;Sparrow - current\x07");
        assert_eq!(integration.last_title_write, Some(retry));
    }

    #[test]
    fn failed_title_update_can_be_retried_without_saving_the_title_again() {
        struct FailedWriter;
        impl Write for FailedWriter {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("unavailable"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut integration = Integration {
            tmux: false,
            ..Integration::new()
        };
        let mut output = Vec::new();
        assert!(integration.set_title(&mut FailedWriter, "first").is_err());
        assert!(!integration.title_saved);
        assert_eq!(integration.current_title, None);
        integration.set_title(&mut output, "first").unwrap();
        assert!(integration.set_title(&mut FailedWriter, "second").is_err());
        assert_eq!(
            integration.current_title.as_deref(),
            Some("Sparrow - first")
        );
        output.clear();
        integration.set_title(&mut output, "second").unwrap();
        assert_eq!(output, b"\x1b]0;Sparrow - second\x07");
    }

    #[test]
    fn all_notification_protocols_send_only_while_the_tab_is_unfocused() {
        for protocol in [
            Protocol::Kitty,
            Protocol::Osc9,
            Protocol::Ghostty,
            Protocol::Osc777,
        ] {
            let mut integration = Integration {
                protocol,
                tmux: false,
                title_saved: false,
                current_title: None,
                last_title_write: None,
                focused: true,
            };
            let notification = Notification::error("Connection lost");
            let mut output = Vec::new();
            integration.notify(&mut output, &notification).unwrap();
            assert!(output.is_empty());
            integration.handle_focus(&Event::FocusLost);
            integration.handle_focus(&Event::Resize(80, 24));
            integration.notify(&mut output, &notification).unwrap();
            assert_eq!(output, protocol.notification(&notification).as_bytes());
            output.clear();
            integration.handle_focus(&Event::FocusGained);
            integration.notify(&mut output, &notification).unwrap();
            integration.handle_focus(&Event::FocusLost);
            // The skipped notification is not buffered or replayed by a focus change.
            assert!(output.is_empty());
        }
    }

    #[test]
    fn focused_notifications_do_not_even_touch_the_output() {
        struct UnusedWriter;
        impl Write for UnusedWriter {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                panic!("focused tab must not write a notification")
            }
            fn flush(&mut self) -> io::Result<()> {
                panic!("focused tab must not flush notification output")
            }
        }
        let integration = Integration::new();
        assert!(integration.focused);
        for notification in [
            Notification::new("Complete", ["Reply"]),
            Notification::error("failure"),
            Notification::new("Permission required", ["git status"]),
        ] {
            integration
                .notify(&mut UnusedWriter, &notification)
                .unwrap();
        }
    }

    #[test]
    fn propagates_output_failure() {
        struct FailedWriter;
        impl Write for FailedWriter {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("unavailable"))
            }
            fn flush(&mut self) -> io::Result<()> {
                panic!("must not flush after failed write")
            }
        }
        assert!(write_sequence(&mut FailedWriter, "notification", false).is_err());
        let mut integration = Integration::new();
        integration.handle_focus(&Event::FocusLost);
        assert!(
            integration
                .notify(&mut FailedWriter, &Notification::error("failure"))
                .is_err()
        );
    }
}
