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
        format!("{} Thinking", spinner(now.saturating_sub(start)))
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

    #[test]
    fn spinner_uses_all_ten_frames_every_eighty_milliseconds() {
        let item: ConversationItem = serde_json::from_value(
            serde_json::json!({"kind":"thinking","text":"","status":"running","startedAt":100}),
        )
        .unwrap();
        for index in 0..20 {
            assert_eq!(
                heading(&item, false, 100 + index * 80),
                format!("{} Thinking", FRAMES[index as usize % 10])
            );
        }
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
            (110999, "1m50s"),
            (120000, "2m0s"),
            (3599999, "59m59s"),
            (3600000, "1h0m"),
            (3660000, "1h1m"),
            (7200000, "2h0m"),
            (9720000, "2h42m"),
            (9759999, "2h42m"),
        ] {
            assert_eq!(duration(time), text);
        }
    }
}
