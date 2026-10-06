use super::*;
use crate::ui::{
    commands::Update,
    render,
    render_test::{app, screen},
};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

fn item(kind: &str, text: &str) -> ConversationItem {
    serde_json::from_value(json!({"kind": kind, "text": text})).unwrap()
}

#[test]
fn hidden_worktree_notices_preserve_local_message_order_and_core_history() {
    let mut creating = item("notice", "Creating worktree");
    creating.status = Some("creatingWorktree".into());
    let mut created = item("notice", "Worktree created (title-style)");
    created.status = Some("worktreeCreated".into());
    let mut failed = item("notice", "Worktree creation failed");
    failed.status = Some("worktreeError".into());
    let items = vec![
        creating,
        created,
        item("user", "/worktree title task"),
        failed,
        item("assistant", "done"),
    ];
    let diagnostics = vec![LocalMessage {
        after: 2,
        item: item("notice", "local error"),
        worktree_preparation: false,
    }];
    let help = LocalMessage {
        after: 4,
        item: item("notice", "help"),
        worktree_preparation: false,
    };
    let display = display_items(&items, &diagnostics, Some(&help));
    let texts: Vec<_> = display.iter().map(|item| item.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "local error",
            "/worktree title task",
            "Worktree creation failed",
            "help",
            "done"
        ]
    );
    assert_eq!(items.len(), 5);
    assert_eq!(items[1].status.as_deref(), Some("worktreeCreated"));
}

#[test]
fn retry_notices_animate_without_expansion_and_disappear_after_success() {
    let mut state = app().state;
    state.items = vec![
        serde_json::from_value(json!({"kind":"notice", "text":"Network error, retrying automatically (1/3)...", "status":"retryError", "startedAt":100})).unwrap(),
        serde_json::from_value(json!({"kind":"notice", "text":"Network error, retrying automatically (2/3)...", "status":"retrying", "startedAt":100})).unwrap(),
    ];
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let area = Rect::new(0, 0, 80, 18);
    cache.update_at(&state, area, &mut scroll, 100);
    let failed = cache.blocks[0].heading.clone();
    let running = cache.blocks[1].heading.clone();
    let ends = cache.ends.clone();
    assert_eq!(cache.active, [1]);
    for block in &cache.blocks {
        assert_eq!(block.height(), 2);
        assert_eq!(block.rows(), 0);
        assert!(!block.expanded);
    }
    cache.update_at(&state, area, &mut scroll, 180);
    assert_eq!(cache.blocks[0].heading, failed);
    assert_ne!(cache.blocks[1].heading, running);
    assert_eq!(cache.ends, ends);
    state.items = vec![item("assistant", "done")];
    cache.invalidate();
    cache.update_at(&state, area, &mut scroll, 260);
    assert_eq!(cache.blocks.len(), 1);
    assert_eq!(cache.blocks[0].item.text, "done");
    assert!(cache.active.is_empty());
    assert_eq!(scroll, 0);
}

#[test]
fn running_thinking_recomputes_its_inline_timer_on_every_tick() {
    let mut state = app().state;
    state.items = vec![
        serde_json::from_value(
            json!({"kind":"thinking", "text":"", "status":"running", "startedAt":100}),
        )
        .unwrap(),
    ];
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let area = Rect::new(0, 0, 80, 18);
    cache.update_at(&state, area, &mut scroll, 1_100);
    assert_eq!(cache.active, [0]);
    let first = cache.blocks[0].heading.clone().unwrap().to_string();
    assert_eq!(first, "⠹ Thought · 1.0s");
    cache.update_at(&state, area, &mut scroll, 2_100);
    let second = cache.blocks[0].heading.clone().unwrap().to_string();
    assert_eq!(second, "⠴ Thought · 2.0s");
}

#[test]
fn completed_work_dates_age_at_midnight_without_state_updates_and_reflow_the_cache() {
    use chrono::{Local, TimeZone};
    let finished = Local
        .with_ymd_and_hms(2026, 10, 6, 22, 21, 0)
        .single()
        .unwrap()
        .timestamp_millis() as u64;
    let before_midnight = Local
        .with_ymd_and_hms(2026, 10, 6, 23, 59, 59)
        .single()
        .unwrap()
        .timestamp_millis() as u64;
    let yesterday = Local
        .with_ymd_and_hms(2026, 10, 7, 0, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis() as u64;
    let older = Local
        .with_ymd_and_hms(2026, 10, 8, 0, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis() as u64;
    let mut state = app().state;
    state.items = vec![
        item("user", &"history\n".repeat(12)),
        serde_json::from_value(json!({
            "kind":"notice", "text":"Worked for", "status":"worked",
            "startedAt":finished - 141_000, "finishedAt":finished
        }))
        .unwrap(),
    ];
    for width in [80, 30] {
        let area = Rect::new(0, 0, width, 6);
        let mut cache = TranscriptCache::default();
        let mut scroll = 0;
        cache.update_at(&state, area, &mut scroll, before_midnight);
        let history = cache.blocks[0].body.lines.as_ptr();
        let today_body = cache.blocks[1].body.lines.as_ptr();
        cache.update_at(&state, area, &mut scroll, before_midnight + 500);
        assert_eq!(cache.blocks[1].body.lines.as_ptr(), today_body);
        scroll = 4;
        for (now, expected) in [
            (before_midnight, "Worked for 2m21s at 22:21"),
            (yesterday, "Worked for 2m21s at Yesterday 22:21"),
            (older, "Worked for 2m21s at 2026/10/06 22:21"),
        ] {
            let previous_total = cache.total;
            let previous_scroll = scroll;
            cache.update_at(&state, area, &mut scroll, now);
            let expected_body = super::super::message_layout::MessageLayout::new(
                ratatui::text::Text::from(expected),
                width - HORIZONTAL_PADDING * 2,
            );
            assert_eq!(cache.blocks[1].body.lines, expected_body.lines);
            assert_eq!(cache.blocks[0].body.lines.as_ptr(), history);
            assert_eq!(
                cache.total,
                cache.blocks.iter().map(MessageBlock::height).sum::<usize>()
            );
            assert_eq!(cache.ends.last(), Some(&cache.total));
            assert_eq!(scroll, previous_scroll + cache.total - previous_total);
            assert!(!cache.dirty);
        }
        // Restoring a session uses its persisted finish time, not the resume time.
        let mut resumed = TranscriptCache::default();
        resumed.update_at(&state, area, &mut 0, older);
        assert_eq!(resumed.blocks[1].body.lines, cache.blocks[1].body.lines);
    }
}

#[test]
fn work_finishing_after_midnight_uses_the_finish_date_not_the_start_date() {
    use chrono::{Local, TimeZone};
    let finished = Local
        .with_ymd_and_hms(2026, 10, 7, 0, 1, 0)
        .single()
        .unwrap()
        .timestamp_millis() as u64;
    let worked = serde_json::from_value(json!({
        "kind":"notice", "text":"Worked for", "status":"worked",
        "startedAt":finished - 141_000, "finishedAt":finished
    }))
    .unwrap();
    let block = MessageBlock::new(&worked, 80, false, finished);
    assert_eq!(block.body.lines[0].to_string(), "Worked for 2m21s at 00:01");
}

#[test]
fn binary_search_matches_linear_visibility_and_ignores_large_offscreen_histories() {
    let mut state = app().state;
    state.items = (0..10_000).map(|_| item("user", "short")).collect();
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    cache.update_at(&state, Rect::new(0, 0, 80, 18), &mut scroll, 0);
    for start in [0, 1, 4, 999, cache.total - 18, cache.total, cache.total + 1] {
        for height in [0, 1, 18, 100] {
            let expected = cache
                .ends
                .iter()
                .enumerate()
                .filter_map(|(index, &bottom)| {
                    let top = if index == 0 { 0 } else { cache.ends[index - 1] };
                    (height > 0 && bottom > start && top < start + height).then_some(index)
                })
                .collect::<Vec<_>>();
            assert_eq!(
                cache.visible_range(start, height).collect::<Vec<_>>(),
                expected
            );
        }
    }
    assert!(cache.visible_range(cache.total - 18, 18).len() <= 6);
}

#[test]
fn jump_to_prev_message_lands_on_each_user_or_agent_top_and_skips_tool_blocks() {
    let mut state = app().state;
    state.items = vec![
        item("user", "one\n1"),
        item("assistant", "two\n2"),
        serde_json::from_value(json!({"kind":"toolCall", "text":"", "toolName":"bash",
            "output":"out\n".repeat(6), "status":"success"}))
        .unwrap(),
        item("assistant", "three\n3"),
        item("user", "four\n4"),
    ];
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let area = Rect::new(0, 0, 40, 6);
    cache.update_at(&state, area, &mut scroll, 0);
    assert_eq!(cache.total, cache.ends.last().copied().unwrap());

    // Top of each user/agent block in document order.
    let tops: Vec<usize> = cache
        .ends
        .iter()
        .enumerate()
        .filter_map(|(index, &end)| {
            let top = if index == 0 { 0 } else { cache.ends[index - 1] };
            (top < end
                && matches!(
                    cache.blocks[index].item.kind,
                    ItemKind::User | ItemKind::Assistant
                ))
            .then_some(top)
        })
        .collect();
    assert_eq!(tops.len(), 4);

    // From the bottom, walking up lands on user/agent tops and then stops at the first.
    let mut scroll = 0;
    let mut landed: Vec<usize> = Vec::new();
    while let Some(next) = cache.jump_to_prev_message(scroll, area) {
        assert!(next > scroll, "{landed:?}");
        scroll = next;
        landed.push(scroll);
    }
    assert!(!landed.is_empty());
    // The final resting scroll puts the earliest message top at the viewport top.
    assert_eq!(landed.last(), Some(&cache.scroll_for_top(tops[0], area)));
    // Each step moves up to exactly one earlier message top: no skips, no repeats.
    let indices: Vec<usize> = landed
        .iter()
        .map(|scroll| {
            tops.iter()
                .position(|&top| cache.scroll_for_top(top, area) == *scroll)
                .expect("landing is a user/agent message top")
        })
        .collect();
    for pair in indices.windows(2) {
        assert_eq!(pair[1] + 1, pair[0], "{indices:?}");
    }
    assert_eq!(*indices.last().unwrap(), 0, "{indices:?}");
}

#[test]
fn idle_scroll_and_clock_ticks_reuse_cached_body_and_height_index() {
    let mut state = app().state;
    state.items = vec![
        item("user", "history\n".repeat(100).as_str()),
        serde_json::from_value(json!({"kind":"toolCall", "text":"", "toolName":"bash",
            "output":"output\n".repeat(10_000), "status":"running", "startedAt":1000}))
        .unwrap(),
        serde_json::from_value(
            json!({"kind":"thinking", "text":"private", "status":"running", "startedAt":1000}),
        )
        .unwrap(),
        serde_json::from_value(
            json!({"kind":"notice", "text":"Compacting context", "status":"compacting", "startedAt":1000}),
        )
        .unwrap(),
    ];
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let area = Rect::new(0, 0, 80, 18);
    cache.update_at(&state, area, &mut scroll, 1000);
    let history = cache.blocks[0].body.lines.as_ptr();
    let output = cache.blocks[1].body.lines.as_ptr();
    let ends = cache.ends.clone();
    let thinking = cache.blocks[2].heading.clone();
    let tool_heading = cache.blocks[1].heading.clone();
    let compaction_heading = cache.blocks[3].heading.clone();
    scroll = 10;
    cache.update_at(&state, area, &mut scroll, 3500);
    assert_eq!(cache.blocks[0].body.lines.as_ptr(), history);
    assert_eq!(cache.blocks[1].body.lines.as_ptr(), output);
    assert!(cache.blocks[1].body.lines.is_empty());
    assert_eq!(cache.blocks[1].rows(), 0);
    assert_eq!(cache.blocks[1].heading, tool_heading);
    assert_ne!(cache.blocks[2].heading, thinking);
    assert_ne!(cache.blocks[3].heading, compaction_heading);
    assert_eq!(cache.blocks[3].height(), 2);
    assert!(!cache.blocks[3].expanded);
    assert_eq!(cache.ends, ends);
    assert!(!cache.dirty);

    state.items[3].status = Some("compacted".into());
    state.items[3].text = "Context compacted".into();
    cache.invalidate();
    cache.update_at(&state, area, &mut scroll, 4000);
    let completed = cache.blocks[3].heading.clone();
    assert!(
        completed
            .as_ref()
            .unwrap()
            .to_string()
            .contains("⌘ Context compacted")
    );
    cache.update_at(&state, area, &mut scroll, 4800);
    assert_eq!(cache.blocks[3].heading, completed);
    assert!(!cache.active.contains(&3));
    assert_eq!(cache.ends, ends);
    assert_eq!(cache.blocks.len(), 4);
}

#[test]
fn height_index_updates_for_changed_prefix_expansion_resize_and_sessions() {
    let mut state = app().state;
    state.items = vec![
        item("user", "first"),
        item("user", "second"),
        item("toolResult", "one\ntwo\nthree"),
    ];
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let area = Rect::new(0, 0, 80, 18);
    cache.update_at(&state, area, &mut scroll, 0);
    let tail = cache.blocks[1].body.lines.as_ptr();
    let old_end = cache.ends[0];
    state.items[0].text.push_str("\nnew row");
    cache.invalidate();
    cache.update_at(&state, area, &mut scroll, 0);
    assert_eq!(cache.ends[0], old_end + 1);
    assert_eq!(cache.blocks[1].body.lines.as_ptr(), tail);
    assert_eq!(
        cache.total,
        cache.blocks.iter().map(MessageBlock::height).sum::<usize>()
    );

    cache.expanded.insert(2);
    cache.invalidate();
    cache.update_at(&state, area, &mut scroll, 0);
    assert_eq!(cache.blocks[2].rows(), 3);
    let output = cache.blocks[2].body.lines.as_ptr();
    cache.update_at(&state, area, &mut scroll, 0);
    assert_eq!(cache.blocks[2].rows(), 3);
    assert_eq!(cache.blocks[2].body.lines.as_ptr(), output);
    cache.update_at(&state, Rect::new(0, 0, 6, 4), &mut scroll, 0);
    assert_eq!(cache.width, 2);
    assert_eq!(
        cache.total,
        cache.blocks.iter().map(MessageBlock::height).sum::<usize>()
    );

    state.items.truncate(1);
    cache.invalidate();
    cache.update_at(&state, area, &mut scroll, 0);
    assert_eq!(cache.ends.len(), 1);
    assert_eq!(cache.total, cache.blocks[0].height());
    state.items.clear();
    cache.invalidate();
    cache.update_at(&state, area, &mut scroll, 0);
    assert_eq!(cache.total, 0);
    assert!(cache.ends.is_empty());
    state.session_id = "new-session".into();
    state.items = vec![item("thinking", "hidden")];
    cache.expanded.insert(0);
    scroll = 100;
    cache.update_at(&state, area, &mut scroll, 0);
    assert_eq!(scroll, 0);
    assert!(cache.expanded.is_empty());
    assert_eq!(cache.blocks[0].rows(), 0);
}

#[test]
fn spinner_ticks_keep_single_line_headings_and_stable_heights_at_narrow_widths() {
    let mut state = app().state;
    state.items = vec![
        serde_json::from_value(json!({"kind":"toolCall", "text":"", "toolName":"bash",
        "command":"x", "status":"running", "startedAt":0}))
        .unwrap(),
    ];
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let area = Rect::new(0, 0, 10, 18); // Six body columns.
    cache.update_at(&state, area, &mut scroll, 9000);
    let output = cache.blocks[0].body.lines.as_ptr();
    let old_total = cache.total;
    cache.update_at(&state, area, &mut scroll, 100_000_000);
    assert_eq!(cache.blocks[0].body.lines.as_ptr(), output);
    assert_eq!(cache.total, old_total);
    assert_eq!(cache.blocks[0].height(), 2);
    assert!(
        cache.blocks[0]
            .heading
            .as_ref()
            .unwrap()
            .to_string()
            .ends_with("...")
    );
    assert_eq!(cache.ends[0], cache.blocks[0].height());
}

#[test]
fn production_state_updates_invalidate_cached_messages() {
    let mut app = app();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut state = app.state.clone();
    state.items = vec![item("user", "BEFORE")];
    app.update(Update::State(state.clone()));
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    assert!(screen(&terminal).contains("BEFORE"));
    state.items[0].text = "AFTER".into();
    app.update(Update::State(state));
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    assert!(screen(&terminal).contains("AFTER"));
    assert!(!screen(&terminal).contains("BEFORE"));
}

#[test]
fn a_single_logical_line_can_scroll_past_u16_max_visual_rows() {
    let mut app = app();
    app.state.items = vec![item("user", &format!("{}TAIL", "X".repeat(70_000 * 6)))];
    let mut terminal = Terminal::new(TestBackend::new(10, 12)).unwrap();
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    assert!(app.cache.blocks[0].rows() > usize::from(u16::MAX));
    assert!(screen(&terminal).contains("TAIL"));
    let body = app.cache.blocks[0].body.lines.as_ptr();
    app.scroll_from_bottom = 100;
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    assert!(!screen(&terminal).contains("TAIL"));
    assert_eq!(app.cache.blocks[0].body.lines.as_ptr(), body);
    app.scroll_from_bottom = 0;
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    assert!(screen(&terminal).contains("TAIL"));
}
