//! Crossterm 0.29 exposes OSC bytes as keys (Alt+], payload, Ctrl+G/Alt+\\),
//! rather than exposing a raw-response event. Reassemble those keys at the
//! transport boundary, before shortcuts or the editor see them. One EventStream
//! remains the sole input owner; probing must never read /dev/tty separately.
//!
//! As in pi-agent 1.x's StdinBuffer, only recognized color-reply headers are
//! protected indefinitely from timeout. A real Alt+] or Escape still recovers.
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

const MAX_RESPONSE: usize = 4096;

pub(super) enum Input {
    Event(Event),
    Color(String),
}

pub(super) struct ColorResponses {
    raw: String,
    keys: Vec<Event>,
    recognized: bool,
    overflowing: bool,
    escape: bool,
    escape_key: Option<Event>,
    started: Option<Instant>,
    header_timeout: Duration,
    ambiguity_timeout: Duration,
}

impl ColorResponses {
    pub(super) fn new(ssh: bool) -> Self {
        Self {
            raw: String::new(),
            keys: Vec::new(),
            recognized: false,
            overflowing: false,
            escape: false,
            escape_key: None,
            started: None,
            header_timeout: Duration::from_millis(if ssh { 1000 } else { 150 }),
            ambiguity_timeout: Duration::from_millis(if ssh { 150 } else { 50 }),
        }
    }

    pub(super) fn reset(&mut self) {
        self.raw.clear();
        self.keys.clear();
        self.recognized = false;
        self.overflowing = false;
        self.escape = false;
        self.escape_key = None;
        self.started = None;
    }

    pub(super) fn expire(&mut self, now: Instant) -> Vec<Input> {
        if !self.recognized
            && self.started.is_some_and(|start| {
                let timeout = if self.raw.len() > 2 {
                    self.header_timeout
                } else {
                    self.ambiguity_timeout
                };
                now.duration_since(start) >= timeout
            })
        {
            let keys = std::mem::take(&mut self.keys);
            self.reset();
            return keys.into_iter().map(Input::Event).collect();
        }
        Vec::new()
    }

    pub(super) fn push(&mut self, event: Event, now: Instant) -> Vec<Input> {
        let mut output = self.expire(now);
        let Event::Key(key) = &event else {
            // Paste is deliberately opaque: literal OSC text in a paste is user
            // content, and resize/focus/mouse events may interleave with replies.
            if !self.recognized {
                output.extend(std::mem::take(&mut self.keys).into_iter().map(Input::Event));
                self.reset();
            }
            output.push(Input::Event(event));
            return output;
        };
        if key.kind != KeyEventKind::Press {
            if !self.recognized {
                output.extend(std::mem::take(&mut self.keys).into_iter().map(Input::Event));
                self.reset();
            }
            output.push(Input::Event(event));
            return output;
        }
        let bytes = match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) => Some("\x1b".to_owned()),
            (KeyCode::Char(c), KeyModifiers::NONE | KeyModifiers::SHIFT) => Some(c.to_string()),
            (KeyCode::Char(c), KeyModifiers::ALT) => Some(format!("\x1b{c}")),
            (KeyCode::Char('g'), KeyModifiers::CONTROL) => Some("\x07".to_owned()),
            _ => None,
        };
        let Some(bytes) = bytes else {
            // Ordinary shortcuts/CSI keys may interleave with network chunks;
            // forwarding them must not expose the reply's delayed tail. CAN and
            // SUB explicitly cancel a control string, as in the VT protocol.
            let cancelled = matches!(
                (key.code, key.modifiers),
                (KeyCode::Char('x' | 'z'), KeyModifiers::CONTROL)
            );
            if !self.recognized {
                output.extend(std::mem::take(&mut self.keys).into_iter().map(Input::Event));
                self.reset();
            } else if cancelled || self.escape {
                if let Some(escape_key) = self.escape_key.take() {
                    output.push(Input::Event(escape_key));
                }
                self.reset();
            }
            output.push(Input::Event(event));
            return output;
        };

        // A new introducer after a held Escape is a separate sequence, not
        // ESC ESC ]. Preserve the earlier Escape and reparse the current event
        // once, or its OSC payload/BEL would escape into application input.
        if bytes.starts_with('\x1b')
            && ((!self.recognized && self.raw == "\x1b") || (self.recognized && self.escape))
        {
            if !self.recognized {
                output.extend(std::mem::take(&mut self.keys).into_iter().map(Input::Event));
            } else if let Some(escape_key) = self.escape_key.take() {
                output.push(Input::Event(escape_key));
            }
            self.reset();
        }

        if self.raw.is_empty() && bytes != "\x1b" && bytes != "\x1b]" {
            output.push(Input::Event(event));
            return output;
        }
        if !self.recognized {
            self.keys.push(event.clone());
            self.started = Some(now);
        }
        for character in bytes.chars() {
            if self.recognized {
                if character == '\x07' || (self.escape && character == '\\') {
                    if !self.overflowing {
                        output.push(Input::Color(self.raw[2..].to_owned()));
                    }
                    self.reset();
                    continue;
                }
                if self.escape {
                    // An ESC not followed by ST starts a new sequence. Drop
                    // the old response, but preserve/reparse the new input.
                    let escape_key = self.escape_key.take();
                    self.reset();
                    self.raw.push('\x1b');
                    self.started = Some(now);
                    if let Some(escape_key) = escape_key {
                        self.keys.push(escape_key);
                    }
                    // Preserve the actual key event, not synthesized payload.
                    self.keys.push(event.clone());
                } else if character == '\x1b' {
                    self.escape = true;
                    if bytes == "\x1b" {
                        self.escape_key = Some(event.clone());
                    }
                    continue;
                }
            }
            if self.raw.len() + character.len_utf8() <= MAX_RESPONSE {
                self.raw.push(character);
            } else {
                // Keep discarding until terminator/cancellation without growing
                // memory or flushing a huge reply into the editor.
                self.overflowing = true;
            }
            if !self.recognized {
                match header(&self.raw) {
                    Header::Complete => {
                        self.recognized = true;
                        self.keys.clear();
                    }
                    Header::Prefix => {}
                    Header::Other => {
                        output.extend(std::mem::take(&mut self.keys).into_iter().map(Input::Event));
                        self.reset();
                        break;
                    }
                }
            }
        }
        output
    }
}

enum Header {
    Prefix,
    Complete,
    Other,
}

fn header(raw: &str) -> Header {
    if raw == "\x1b" || raw == "\x1b]" {
        return Header::Prefix;
    }
    let Some(body) = raw.strip_prefix("\x1b]") else {
        return Header::Other;
    };
    if body.starts_with("10;") || body.starts_with("11;") {
        return Header::Complete;
    }
    if "10;".starts_with(body) || "11;".starts_with(body) || "4;".starts_with(body) {
        return Header::Prefix;
    }
    if let Some(index) = body.strip_prefix("4;") {
        let number = index.strip_suffix(';').unwrap_or(index);
        if !number.is_empty()
            && number.len() <= 3
            && number.bytes().all(|byte| byte.is_ascii_digit())
        {
            return if index.ends_with(';') {
                Header::Complete
            } else {
                Header::Prefix
            };
        }
    }
    Header::Other
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn key(c: char, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char(c), modifiers))
    }
    fn feed(filter: &mut ColorResponses, text: &str, now: Instant) -> Vec<Input> {
        text.chars()
            .flat_map(|c| filter.push(key(c, KeyModifiers::NONE), now))
            .collect()
    }
    fn begin(filter: &mut ColorResponses, now: Instant) {
        assert!(filter.push(key(']', KeyModifiers::ALT), now).is_empty());
    }

    #[test]
    fn late_fragmented_bel_reply_never_becomes_text_or_ctrl_g() {
        let mut filter = ColorResponses::new(true);
        let now = Instant::now();
        begin(&mut filter, now);
        assert!(feed(&mut filter, "11;", now).is_empty());
        let late = now + Duration::from_secs(5);
        assert!(filter.expire(late).is_empty());
        assert!(feed(&mut filter, "rgb:1d1d/1d1d/2020", late).is_empty());
        let output = filter.push(key('g', KeyModifiers::CONTROL), late);
        assert!(matches!(&output[..], [Input::Color(body)] if body == "11;rgb:1d1d/1d1d/2020"));
        assert!(matches!(
            &filter.push(key('g', KeyModifiers::CONTROL), late)[..],
            [Input::Event(_)]
        ));
        assert!(matches!(
            &feed(&mut filter, "a", late)[..],
            [Input::Event(_)]
        ));
    }

    #[test]
    fn split_escape_introducer_and_st_terminator() {
        let mut filter = ColorResponses::new(true);
        let now = Instant::now();
        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(filter.push(esc.clone(), now).is_empty());
        assert!(feed(&mut filter, "]4;2;#2ec27e", now + Duration::from_millis(60)).is_empty());
        assert!(filter.push(esc, now + Duration::from_secs(2)).is_empty());
        let output = feed(&mut filter, "\\", now + Duration::from_secs(5));
        assert!(matches!(&output[..], [Input::Color(body)] if body == "4;2;#2ec27e"));
    }

    #[test]
    fn alt_st_multiple_replies_and_paste_are_preserved() {
        let mut filter = ColorResponses::new(false);
        let now = Instant::now();
        for body in ["10;#ffffff", "11;#000000", "4;0;#000000"] {
            begin(&mut filter, now);
            assert!(feed(&mut filter, body, now).is_empty());
            assert!(
                matches!(&filter.push(key('\\', KeyModifiers::ALT), now)[..], [Input::Color(value)] if value == body)
            );
        }
        let paste = Event::Paste("literal \x1b]10;rgb:ff/ff/ff\x07".into());
        assert!(
            matches!(&filter.push(paste.clone(), now)[..], [Input::Event(event)] if event == &paste)
        );
    }

    #[test]
    fn ambiguous_alt_and_escape_recover_without_losing_keys() {
        let mut filter = ColorResponses::new(true);
        let now = Instant::now();
        begin(&mut filter, now);
        assert!(feed(&mut filter, "1", now).is_empty());
        let recovered = filter.expire(now + Duration::from_secs(2));
        assert_eq!(recovered.len(), 2);
        begin(&mut filter, now);
        let recovered = feed(&mut filter, "draft", now);
        assert_eq!(recovered.len(), 6); // Alt+] and all ordinary characters
        assert!(
            filter
                .push(
                    Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                    now
                )
                .is_empty()
        );
        assert_eq!(filter.expire(now + Duration::from_secs(1)).len(), 1);
    }

    #[test]
    fn ssh_header_fragments_get_an_inter_byte_reassembly_window() {
        let mut filter = ColorResponses::new(true);
        let now = Instant::now();
        begin(&mut filter, now);
        assert!(feed(&mut filter, "1", now).is_empty());
        assert!(filter.expire(now + Duration::from_millis(200)).is_empty());
        assert!(feed(&mut filter, "1;", now + Duration::from_millis(300)).is_empty());
        assert!(filter.expire(now + Duration::from_secs(5)).is_empty());
        feed(
            &mut filter,
            "rgb:ffff/ffff/ffff",
            now + Duration::from_secs(5),
        );
        assert!(matches!(
            &filter.push(
                key('g', KeyModifiers::CONTROL),
                now + Duration::from_secs(5)
            )[..],
            [Input::Color(_)]
        ));
    }

    #[test]
    fn shortcuts_interleave_without_exposing_a_delayed_tail() {
        let mut filter = ColorResponses::new(true);
        let now = Instant::now();
        begin(&mut filter, now);
        feed(&mut filter, "11;rgb:", now);
        let arrow = Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert!(
            matches!(&filter.push(arrow.clone(), now)[..], [Input::Event(event)] if event == &arrow)
        );
        assert!(feed(&mut filter, "ffff/ffff/ffff", now + Duration::from_secs(5)).is_empty());
        assert!(matches!(
            &filter.push(
                key('g', KeyModifiers::CONTROL),
                now + Duration::from_secs(5)
            )[..],
            [Input::Color(_)]
        ));
    }

    #[test]
    fn escape_recovery_and_suspend_reset_preserve_following_input() {
        let mut filter = ColorResponses::new(true);
        let now = Instant::now();
        begin(&mut filter, now);
        feed(&mut filter, "11;broken", now);
        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        filter.push(esc.clone(), now);
        let output = feed(&mut filter, "x", now);
        assert!(matches!(&output[..], [Input::Event(first), Input::Event(_)] if first == &esc));
        begin(&mut filter, now);
        feed(&mut filter, "11;broken", now);
        filter.reset();
        assert_eq!(feed(&mut filter, "draft", now).len(), 5);
    }

    #[test]
    fn held_escape_does_not_hide_a_new_osc_introducer() {
        let now = Instant::now();
        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        for broken_reply in [false, true] {
            let mut filter = ColorResponses::new(true);
            if broken_reply {
                begin(&mut filter, now);
                feed(&mut filter, "11;broken", now);
            }
            assert!(filter.push(esc.clone(), now).is_empty());
            let output = filter.push(key(']', KeyModifiers::ALT), now);
            assert!(matches!(&output[..], [Input::Event(event)] if event == &esc));
            assert!(feed(&mut filter, "10;#ffffff", now).is_empty());
            assert!(
                matches!(&filter.push(key('g', KeyModifiers::CONTROL), now)[..], [Input::Color(body)] if body == "10;#ffffff")
            );
        }
    }

    #[test]
    fn releases_and_repeats_do_not_overtake_buffered_press_events() {
        let now = Instant::now();
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            let mut filter = ColorResponses::new(true);
            let press = key(']', KeyModifiers::ALT);
            filter.push(press.clone(), now);
            let repeat = Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char(']'),
                KeyModifiers::ALT,
                kind,
            ));
            let output = filter.push(repeat.clone(), now);
            assert!(
                matches!(&output[..], [Input::Event(first), Input::Event(second)] if first == &press && second == &repeat)
            );
        }
    }

    #[test]
    fn cancellation_resynchronizes_and_oversized_reply_is_bounded() {
        let mut filter = ColorResponses::new(true);
        let now = Instant::now();
        begin(&mut filter, now);
        feed(&mut filter, "10;", now);
        feed(&mut filter, &"x".repeat(MAX_RESPONSE * 2), now);
        assert!(filter.raw.len() <= MAX_RESPONSE);
        assert!(filter.keys.is_empty());
        assert!(filter.push(key('g', KeyModifiers::CONTROL), now).is_empty());
        begin(&mut filter, now);
        feed(&mut filter, "11;unterminated", now);
        let ctrl_c = key('c', KeyModifiers::CONTROL);
        assert!(
            matches!(&filter.push(ctrl_c.clone(), now)[..], [Input::Event(event)] if event == &ctrl_c)
        );
        begin(&mut filter, now);
        feed(&mut filter, "11;broken", now);
        begin(&mut filter, now); // new OSC cancels the broken one
        feed(&mut filter, "10;#ffffff", now);
        assert!(
            matches!(&filter.push(key('g', KeyModifiers::CONTROL), now)[..], [Input::Color(body)] if body == "10;#ffffff")
        );
    }
}
