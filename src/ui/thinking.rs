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
    let start = item.started_at.unwrap_or(now);
    if item.status.as_deref() == Some("running") {
        let elapsed = now.saturating_sub(start);
        format!("{} Thinking · {}", spinner(elapsed), duration(elapsed))
    } else {
        format!(
            "{} Thought · {}",
            if expanded { "-" } else { "+" },
            duration(item.finished_at.unwrap_or(start).saturating_sub(start))
        )
    }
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
        let item = running();
        for index in 0..20 {
            let elapsed = index * 80;
            assert_eq!(
                heading(&item, false, 100 + elapsed),
                format!(
                    "{} Thinking · {}",
                    FRAMES[index as usize % 10],
                    duration(elapsed)
                )
            );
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
                format!("{} Thinking · {timer}", spinner(elapsed))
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
}
