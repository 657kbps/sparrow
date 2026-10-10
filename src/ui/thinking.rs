use super::{markdown, tool};
use crate::protocol::ConversationItem;

// One border column followed by two blank columns before the body.
pub(super) const BODY_INSET: u16 = 3;
const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn duration(milliseconds: u64) -> String {
    if milliseconds >= 3_600_000 {
        format!(
            "{}h{}m",
            milliseconds / 3_600_000,
            milliseconds / 60_000 % 60
        )
    } else if milliseconds >= 60_000 {
        format!("{}m{}s", milliseconds / 60_000, milliseconds / 1000 % 60)
    } else {
        format!("{:.1}s", milliseconds.max(100) as f64 / 1000.0)
    }
}

pub fn spinner(elapsed: u64) -> &'static str {
    FRAMES[((elapsed / 80) % 10) as usize]
}

pub fn heading(item: &ConversationItem, expanded: bool, now: u64) -> String {
    if item.status.as_deref() == Some("running") {
        // A round without a recorded thinking clock (thinking that only
        // returned in the final fold) has no truthful duration to show.
        let elapsed = item.started_at.map(|start| now.saturating_sub(start));
        let timed = elapsed
            .map(|elapsed| format!(" · {}", duration(elapsed)))
            .unwrap_or_default();
        format!("~ Thinking{timed}")
    } else {
        let timed = match (item.started_at, item.finished_at) {
            (Some(start), Some(finished)) => {
                format!(" · {}", duration(finished.saturating_sub(start)))
            }
            _ => String::new(),
        };
        format!("{} Thought{}", if expanded { "-" } else { "+" }, timed)
    }
}

pub fn body(item: &ConversationItem) -> String {
    tool::trim_blank_edges(&markdown::sanitize(&item.text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running() -> ConversationItem {
        serde_json::from_value(
            serde_json::json!({"kind":"thinking","text":"","status":"running","startedAt":100}),
        )
        .unwrap()
    }

    #[test]
    fn spinner_uses_all_ten_frames_every_eighty_milliseconds() {
        for index in 0..20 {
            let elapsed = index * 80;
            assert_eq!(spinner(elapsed), FRAMES[index as usize % 10]);
        }
    }

    #[test]
    fn the_live_timer_ticks_with_the_thinking_label() {
        let item = running();
        for (elapsed, timer) in [
            (0, "0.1s"),
            (1_000, "1.0s"),
            (59_900, "59.9s"),
            (60_000, "1m0s"),
            (92_000, "1m32s"),
            (3_600_000, "1h0m"),
            (10_200_000, "2h50m"),
        ] {
            assert_eq!(
                heading(&item, false, 100 + elapsed),
                format!("~ Thinking · {timer}")
            );
        }
    }

    #[test]
    fn finished_thoughts_drop_the_progress_tense() {
        let mut item = running();
        item.status = Some("success".into());
        item.finished_at = Some(2_100);
        assert_eq!(heading(&item, false, 3_000), "+ Thought · 2.0s");
        assert_eq!(heading(&item, true, 3_000), "- Thought · 2.0s");
    }

    #[test]
    fn thinking_without_a_recorded_clock_shows_no_duration() {
        // Thinking that only returned in the final fold, or rounds recorded
        // before the thinking clock existed, cannot say when thinking ran.
        let mut live = running();
        live.started_at = None;
        assert_eq!(heading(&live, false, 3_000), "~ Thinking");
        let mut done = live.clone();
        done.status = Some("success".into());
        done.finished_at = Some(2_100);
        assert_eq!(heading(&done, false, 3_000), "+ Thought");
        assert_eq!(heading(&done, true, 3_000), "- Thought");
        // A start without a finish is equally untimeable.
        let mut unmeasured = running();
        unmeasured.status = Some("success".into());
        assert_eq!(heading(&unmeasured, false, 3_000), "+ Thought");
    }

    #[test]
    fn time_boundaries() {
        for (time, text) in [
            (0, "0.1s"),
            (1, "0.1s"),
            (49, "0.1s"),
            (50, "0.1s"),
            (99, "0.1s"),
            (100, "0.1s"),
            (149, "0.1s"),
            (150, "0.1s"),
            (200, "0.2s"),
            (1000, "1.0s"),
            (59900, "59.9s"),
            (60000, "1m0s"),
            (63000, "1m3s"),
            (92000, "1m32s"),
            (110999, "1m50s"),
            (120000, "2m0s"),
            (3599999, "59m59s"),
            (3600000, "1h0m"),
            (3660000, "1h1m"),
            (7200000, "2h0m"),
            (9720000, "2h42m"),
            (10200000, "2h50m"),
            (9759999, "2h42m"),
        ] {
            assert_eq!(duration(time), text);
        }
    }

    #[test]
    fn body_drops_blank_edge_lines_and_trailing_line_whitespace_while_keeping_interior_lines() {
        for (text, expected) in [
            ("\n\nTHOUGHT", "THOUGHT"),
            ("THOUGHT\n", "THOUGHT"),
            ("THOUGHT\n\n\n", "THOUGHT"),
            ("\nTHOUGHT\n", "THOUGHT"),
            ("  \t\nTHOUGHT\n \t ", "THOUGHT"),
            ("THOUGHT   \t\n\n", "THOUGHT"),
            ("  indented\nline  \n", "  indented\nline"),
            ("\n\nfirst\n  \nsecond\n\n", "first\n\nsecond"),
            ("only\n\nlines", "only\n\nlines"),
            ("\n\n\n", ""),
            ("  \t \n ", ""),
            ("", ""),
        ] {
            let mut item = running();
            item.text = text.into();
            assert_eq!(body(&item), expected, "{text:?}");
        }
    }
}
