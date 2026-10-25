use crate::protocol::{AgentState, ItemKind};
use std::io::{self, Write};

pub(super) fn session_id(state: &AgentState) -> Option<&str> {
    (!state.session_id.is_empty() && state.items.iter().any(|item| item.kind == ItemKind::User))
        .then_some(state.session_id.as_str())
}

pub(super) fn write(output: &mut impl Write, session_id: Option<&str>) -> io::Result<()> {
    if let Some(id) = session_id {
        writeln!(output, "Resume this session with: sparrow --resume {}", id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state(id: &str, items: serde_json::Value) -> AgentState {
        serde_json::from_value(json!({
            "sessionId": id, "revision": 0, "cwd": "/test", "busy": false,
            "items": items, "modelName": "Test", "thinkingLevel": "off",
            "contextWindow": 100, "contextTokens": 0, "error": null
        }))
        .unwrap()
    }

    #[test]
    fn prints_english_command_for_the_current_conversation() {
        let state = state("current-session", json!([{"kind":"user", "text":"hello"}]));
        let mut output = Vec::new();
        write(&mut output, session_id(&state)).unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "Resume this session with: sparrow --resume current-session\n"
        );
    }

    #[test]
    fn empty_sessions_and_local_notices_do_not_print_a_hint() {
        for items in [json!([]), json!([{"kind":"notice", "text":"help"}])] {
            let mut output = Vec::new();
            write(&mut output, session_id(&state("new-session", items))).unwrap();
            assert!(output.is_empty());
        }
    }

    #[test]
    fn switching_to_a_new_session_does_not_reuse_the_previous_id() {
        let mut output = Vec::new();
        let mut current = state("previous", json!([{"kind":"user", "text":"hello"}]));
        current.session_id = "new-session".into();
        current.items.clear();
        write(&mut output, session_id(&current)).unwrap();
        assert!(output.is_empty());

        current = state(
            "resumed-session",
            json!([{"kind":"user", "text":"old message"}]),
        );
        write(&mut output, session_id(&current)).unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "Resume this session with: sparrow --resume resumed-session\n"
        );
    }

    #[test]
    fn closed_output_returns_an_error_without_panicking() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let state = state("session", json!([{"kind":"user", "text":"hello"}]));
        assert!(write(&mut Closed, session_id(&state)).is_err());
    }
}
