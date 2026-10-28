use super::*;
use crate::ui::{
    commands::Update,
    render,
    render_test::{app, screen},
};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, style::Modifier};
use serde_json::json;
use tokio::sync::mpsc;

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
    assert_eq!(first, "~ Thinking · 1.0s");
    cache.update_at(&state, area, &mut scroll, 2_100);
    let second = cache.blocks[0].heading.clone().unwrap().to_string();
    assert_eq!(second, "~ Thinking · 2.0s");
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
fn jump_to_prev_message_walks_user_messages_and_each_turns_final_message() {
    let mut state = app().state;
    let mut worked = item("notice", "Worked for 1.0s");
    worked.status = Some("worked".into());
    state.items = vec![
        item("user", "A\nline\nline\nline"),
        item("assistant", "B"),
        serde_json::from_value(json!({"kind":"toolCall", "text":"", "toolName":"bash",
            "output":"out\n".repeat(4), "status":"success"}))
        .unwrap(),
        item("assistant", "C"),
        item("assistant", "D"),
        worked,
        item("user", "E\nline\nline\nline"),
        item("assistant", "F"),
        item("assistant", "G\n\nG\n\nG\n\nG\n\nG"),
    ];
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let area = Rect::new(0, 0, 40, 8);
    cache.update_at(&state, area, &mut scroll, 0);
    let top = |index: usize| if index == 0 { 0 } else { cache.ends[index - 1] };
    // A and E are user messages; D and G close their turns. B, C and F are
    // intermediate agent messages and the notice trails the ending message:
    // all four are skipped, so each jump lands on the target before them.
    let targets = [top(0), top(4), top(6), top(8)];
    for pair in targets.windows(2).rev() {
        assert_eq!(
            cache.jump_to_prev_message(cache.scroll_for_top(pair[1], area), area),
            Some(cache.scroll_for_top(pair[0], area)),
        );
    }
    assert_eq!(
        cache.jump_to_prev_message(cache.scroll_for_top(targets[0], area), area),
        None
    );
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

#[test]
fn shrinking_editor_reuses_message_rows_without_adding_bottom_slack() {
    for busy in [false, true] {
        let mut app = app();
        app.state.busy = busy;
        app.state.items = vec![item(
            "assistant",
            &format!("{}end-marker", "word ".repeat(400)),
        )];
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render::render(frame, &mut app))
            .unwrap();
        let initial_area = app.message_area;
        let initial_rows: Vec<_> = screen(&terminal)
            .lines()
            .take(usize::from(initial_area.height))
            .map(str::to_owned)
            .collect();

        // Both explicit newlines and visual wrapping can enlarge the editor.
        // Repeating the cycle must not accumulate a blank band below messages.
        for draft in ["draft\n".repeat(6), "wide ".repeat(120)] {
            app.editor.insert_str(draft);
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            assert!(app.message_area.height < initial_area.height);
            assert_eq!(app.cache.slack, 0);

            app.editor = crate::ui::input::draft();
            terminal
                .draw(|frame| render::render(frame, &mut app))
                .unwrap();
            assert_eq!(app.message_area, initial_area);
            assert_eq!(app.scroll_from_bottom, 0);
            assert_eq!(app.cache.slack, 0, "busy={busy}");
            let rows: Vec<_> = screen(&terminal)
                .lines()
                .take(usize::from(initial_area.height))
                .map(str::to_owned)
                .collect();
            assert_eq!(rows, initial_rows);
        }
    }
}

#[test]
fn shrinking_editor_preserves_the_anchor_when_scrolled_up() {
    let mut app = app();
    app.state.items = vec![item("notice", &format!("{}TAIL", "line\n".repeat(100)))];
    app.editor.insert_str("draft\n".repeat(6));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    app.scroll_from_bottom = 30;
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    let before = app
        .cache
        .start(app.scroll_from_bottom, usize::from(app.message_area.height));
    let small_height = app.message_area.height;

    app.editor = crate::ui::input::draft();
    terminal
        .draw(|frame| render::render(frame, &mut app))
        .unwrap();
    assert!(app.message_area.height > small_height);
    assert_eq!(app.cache.slack, 0);
    assert_eq!(
        app.cache
            .start(app.scroll_from_bottom, usize::from(app.message_area.height)),
        before
    );
}

#[test]
fn hidden_band_rows_stay_blank_below_the_conversation_instead_of_sliding_it() {
    let mut app = app();
    app.state.busy = true;
    app.state.items = vec![item(
        "assistant",
        &(0..400)
            .map(|i| format!("line-{i:03} "))
            .collect::<String>(),
    )];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    let running = screen(&terminal);
    let band = running
        .lines()
        .position(|line| line.contains("..."))
        .unwrap();
    // The turn ends with nothing new to show: the rows the band hands back stay blank
    // below the conversation instead of sliding the messages the user is reading down.
    let mut idle = app.state.clone();
    idle.busy = false;
    app.update(Update::State(idle));
    terminal
        .draw(|frame| {
            render::render_frame(frame, &mut app);
        })
        .unwrap();
    let finished = screen(&terminal);
    assert_eq!(
        finished.lines().take(band).collect::<Vec<_>>(),
        running.lines().take(band).collect::<Vec<_>>()
    );
    assert!(finished.lines().nth(band).unwrap().trim().is_empty());
    assert!(finished.lines().nth(band + 1).unwrap().trim().is_empty());
}

#[test]
fn new_rows_spend_the_reserved_band_rows_before_the_conversation_moves() {
    let area = Rect::new(0, 0, 80, 10);
    let state = AgentState {
        items: vec![item(
            "assistant",
            &(0..200)
                .map(|i| format!("line-{i:03} "))
                .collect::<String>(),
        )],
        ..app().state
    };
    let run = |band_rows: u16| {
        let mut cache = TranscriptCache::default();
        let mut scroll = 0;
        // First frame with the band visible, then the band gives its rows back.
        cache.update_with_local_messages(
            &state,
            &[],
            None,
            Viewport::new(Rect::new(0, 0, 80, 8), band_rows, 0),
            &mut scroll,
        );
        cache.update_with_local_messages(
            &state,
            &[],
            None,
            Viewport::new(area, band_rows, 0),
            &mut scroll,
        );
        let before = cache.start(scroll, 10);
        let mut grown = state.clone();
        grown.items[0].text.push_str(&"more ".repeat(40));
        cache.invalidate();
        cache.update_with_local_messages(
            &grown,
            &[],
            None,
            Viewport::new(area, band_rows, 0),
            &mut scroll,
        );
        (before, cache.start(scroll, 10))
    };
    let (pinned, after_pinned) = run(0);
    let (rested, after_rested) = run(2);
    // New content fills the rows the band left before the conversation scrolls on; from
    // there the tail follows as it always did.
    assert_eq!(rested, pinned + 2);
    assert!(after_rested > rested);
    assert_eq!(after_rested, after_pinned);
}

#[test]
fn viewport_shrink_bounds_slack_and_preserves_scroll_and_expansion_anchors() {
    let state = AgentState {
        items: vec![item("notice", &format!("{}TAIL", "line\n".repeat(98)))],
        ..app().state
    };
    let area = Rect::new(0, 0, 80, 10);
    let small = Rect::new(0, 0, 80, 1);
    for (mut scroll, anchor) in [(3, false), (0, true)] {
        let mut cache = TranscriptCache::default();
        let mut initial_scroll = 0;
        cache.update_with_local_messages(
            &state,
            &[],
            None,
            Viewport::new(Rect::new(0, 0, 80, 8), 2, 0),
            &mut initial_scroll,
        );
        cache.update_with_local_messages(
            &state,
            &[],
            None,
            Viewport::new(area, 2, 0),
            &mut initial_scroll,
        );
        assert_eq!(cache.slack, 2);
        let before = cache.start(scroll, 10);
        cache.anchor = anchor;

        cache.update_with_local_messages(
            &state,
            &[],
            None,
            Viewport::new(small, 2, 0),
            &mut scroll,
        );
        assert_eq!(cache.slack, 0);
        assert_eq!(cache.start(scroll, 1), before);

        // One row above the bottom should show the tail, not stale blank band rows.
        scroll = 1;
        let mut terminal = Terminal::new(TestBackend::new(80, 1)).unwrap();
        for _ in 0..2 {
            cache.update_with_local_messages(
                &state,
                &[],
                None,
                Viewport::new(small, 2, 0),
                &mut scroll,
            );
            terminal
                .draw(|frame| {
                    cache.draw(frame, small, scroll);
                })
                .unwrap();
            assert!(screen(&terminal).contains("TAIL"));
        }
    }
}

#[test]
fn smaller_band_budget_bounds_slack_without_moving_scrolled_content() {
    let state = AgentState {
        items: vec![item("notice", &"line\n".repeat(100))],
        ..app().state
    };
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let area = Rect::new(0, 0, 80, 10);
    cache.update_with_local_messages(
        &state,
        &[],
        None,
        Viewport::new(Rect::new(0, 0, 80, 8), 2, 0),
        &mut scroll,
    );
    cache.update_with_local_messages(&state, &[], None, Viewport::new(area, 2, 0), &mut scroll);
    assert_eq!(cache.slack, 2);
    scroll = 3;
    let before = cache.start(scroll, 10);

    cache.update_with_local_messages(&state, &[], None, Viewport::new(area, 0, 0), &mut scroll);
    assert_eq!(cache.slack, 0);
    assert_eq!(scroll, 1);
    assert_eq!(cache.start(scroll, 10), before);
}

#[test]
fn menu_close_does_not_add_slack_and_preserves_existing_status_slack() {
    let state = AgentState {
        items: vec![item(
            "assistant",
            &(0..200)
                .map(|i| format!("line-{i:03} "))
                .collect::<String>(),
        )],
        ..app().state
    };
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let full = Rect::new(0, 0, 80, 18);
    let with_menu = Rect::new(0, 0, 80, 12);

    // Initially closed, band_rows = 2, menu_rows = 0: no slack.
    cache.update_with_local_messages(&state, &[], None, Viewport::new(full, 2, 0), &mut scroll);
    assert_eq!(cache.slack, 0);

    // Open menu: visible height shrinks to 12, menu_rows = 6.
    cache.update_with_local_messages(
        &state,
        &[],
        None,
        Viewport::new(with_menu, 2, 6),
        &mut scroll,
    );
    assert_eq!(cache.slack, 0);

    // Close menu: visible height expands back to 18, menu_rows = 0.
    // Menu expansion must NOT be mistaken for status band changes.
    cache.update_with_local_messages(&state, &[], None, Viewport::new(full, 2, 0), &mut scroll);
    assert_eq!(cache.slack, 0);

    // Simulate status band handing back 2 rows (viewport height 16 -> 18 with 2 resting rows).
    let with_band = Rect::new(0, 0, 80, 16);
    let mut band_cache = TranscriptCache::default();
    let mut band_scroll = 0;
    band_cache.update_with_local_messages(
        &state,
        &[],
        None,
        Viewport::new(with_band, 2, 0),
        &mut band_scroll,
    );
    band_cache.update_with_local_messages(
        &state,
        &[],
        None,
        Viewport::new(full, 2, 0),
        &mut band_scroll,
    );
    assert_eq!(band_cache.slack, 2);

    // Open and close menu while status band slack is already present.
    // Menu opens: visible height 18 -> 12, menu_rows = 6.
    band_cache.update_with_local_messages(
        &state,
        &[],
        None,
        Viewport::new(with_menu, 2, 6),
        &mut band_scroll,
    );
    assert_eq!(band_cache.slack, 2);

    // Menu closes: visible height 12 -> 18, menu_rows = 0.
    band_cache.update_with_local_messages(
        &state,
        &[],
        None,
        Viewport::new(full, 2, 0),
        &mut band_scroll,
    );
    // Existing status band slack must remain preserved.
    assert_eq!(band_cache.slack, 2);
}

#[test]
fn menu_open_and_close_preserves_scroll_anchor() {
    let state = AgentState {
        items: vec![item(
            "assistant",
            &(0..400)
                .map(|i| format!("line-{i:03} "))
                .collect::<String>(),
        )],
        ..app().state
    };
    let mut cache = TranscriptCache::default();
    let mut scroll = 0;
    let full = Rect::new(0, 0, 80, 18);
    let with_menu = Rect::new(0, 0, 80, 12);

    cache.update_with_local_messages(&state, &[], None, Viewport::new(full, 2, 0), &mut scroll);

    // User scrolls up by 10 lines.
    scroll = 10;
    let top_before = cache.start(scroll, 18);

    // Menu opens: visible viewport shrinks from 18 to 12.
    cache.update_with_local_messages(
        &state,
        &[],
        None,
        Viewport::new(with_menu, 2, 6),
        &mut scroll,
    );
    // Scroll adjusts to keep top row anchored at top of visible area.
    assert_eq!(cache.start(scroll, 12), top_before);
    assert_eq!(scroll, 16);

    // Menu closes: visible viewport expands back to 18.
    cache.update_with_local_messages(&state, &[], None, Viewport::new(full, 2, 0), &mut scroll);
    assert_eq!(cache.start(scroll, 18), top_before);
    assert_eq!(scroll, 10);
}

fn mouse(app: &mut crate::ui::App, kind: MouseEventKind, x: u16, y: u16) {
    let (commands, _) = mpsc::channel(8);
    app.handle(
        Event::Mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }),
        &commands,
    );
}

#[test]
fn generic_expanded_tools_exclude_border_from_selection_and_highlight() {
    let mut app = app();
    app.state.items = vec![
        serde_json::from_value(json!({
            "kind": "toolCall",
            "text": "",
            "toolName": "bash",
            "command": "echo test",
            "output": "first line\nsecond line",
            "status": "success",
        }))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    // Expand bash tool
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, 0);
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("- Shell echo test"));
    assert!(text.contains("first line"));

    // Multi-line selection starting at the decorative border (col 2).
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 2);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 30, 3);
    // Draw while dragging to verify highlight
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    // Decorative border columns must NOT be highlighted.
    assert!(!buf[(2, 2)].modifier.contains(Modifier::REVERSED));
    assert!(!buf[(2, 3)].modifier.contains(Modifier::REVERSED));
    // Actual text content columns MUST be highlighted.
    assert!(buf[(5, 2)].modifier.contains(Modifier::REVERSED));
    assert!(buf[(5, 3)].modifier.contains(Modifier::REVERSED));

    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 30, 3);
    // Copied text must not include decorative border
    assert_eq!(
        app.clipboard.take().as_deref(),
        Some("first line\nsecond line")
    );

    // Partial selection starting at decorative border (col 2) and ending at col 9 ("first").
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 2);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 9, 2);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 9, 2);
    assert_eq!(app.clipboard.take().as_deref(), Some("first"));
}

#[test]
fn generic_expanded_tool_partial_selection_preserves_source_pipe_and_excludes_border() {
    let mut app = app();
    app.state.items = vec![
        serde_json::from_value(json!({
            "kind": "toolCall",
            "text": "",
            "toolName": "bash",
            "command": "cat foo",
            "output": "first │ line\nsecond │ line",
            "status": "success",
        }))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 4, 0);
    terminal.draw(|f| render::render(f, &mut app)).unwrap();

    // Partial drag covering the source content pipe symbol on row 2: from col 8 ("st │ l") to col 13.
    // Content starts at col 5: "first │ line" has 'f'=5, 'i'=6, 'r'=7, 's'=8, 't'=9, ' '=10, '│'=11, ' '=12, 'l'=13.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 8, 2);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 13, 2);
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    assert!(!buf[(2, 2)].modifier.contains(Modifier::REVERSED)); // border
    assert!(buf[(11, 2)].modifier.contains(Modifier::REVERSED)); // source pipe
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 13, 2);
    assert_eq!(app.clipboard.take().as_deref(), Some("st │ l"));

    // Partial multi-line selection covering source pipes on both rows.
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 11, 2);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 13, 3);
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer();
    assert!(!buf[(2, 2)].modifier.contains(Modifier::REVERSED)); // border row 2
    assert!(!buf[(2, 3)].modifier.contains(Modifier::REVERSED)); // border row 3
    assert!(buf[(11, 2)].modifier.contains(Modifier::REVERSED)); // source pipe row 2
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 13, 3);
    assert_eq!(app.clipboard.take().as_deref(), Some("│ line\nsecond │"));
}

#[test]
fn read_without_file_preview_and_mcp_exclude_border_from_selection() {
    // Read tool without file preview (e.g. non-file output)
    let mut app_read = app();
    app_read.state.items = vec![
        serde_json::from_value(json!({
            "kind": "toolCall",
            "text": "",
            "toolName": "read",
            "command": "instruction",
            "output": "read content 1\nread content 2",
            "status": "success",
        }))
        .unwrap(),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| render::render(f, &mut app_read)).unwrap();
    mouse(&mut app_read, MouseEventKind::Up(MouseButton::Left), 4, 0);
    terminal.draw(|f| render::render(f, &mut app_read)).unwrap();
    mouse(&mut app_read, MouseEventKind::Down(MouseButton::Left), 2, 2);
    mouse(
        &mut app_read,
        MouseEventKind::Drag(MouseButton::Left),
        30,
        3,
    );
    mouse(&mut app_read, MouseEventKind::Up(MouseButton::Left), 30, 3);
    assert_eq!(
        app_read.clipboard.take().as_deref(),
        Some("read content 1\nread content 2")
    );

    // MCP tool call
    let mut app_mcp = app();
    app_mcp.state.items = vec![
        serde_json::from_value(json!({
            "kind": "toolCall",
            "text": "",
            "toolName": "mcp",
            "command": "query server",
            "output": "mcp result 1\nmcp result 2",
            "status": "success",
        }))
        .unwrap(),
    ];
    terminal.draw(|f| render::render(f, &mut app_mcp)).unwrap();
    mouse(&mut app_mcp, MouseEventKind::Up(MouseButton::Left), 4, 0);
    terminal.draw(|f| render::render(f, &mut app_mcp)).unwrap();
    mouse(&mut app_mcp, MouseEventKind::Down(MouseButton::Left), 2, 2);
    mouse(&mut app_mcp, MouseEventKind::Drag(MouseButton::Left), 30, 3);
    mouse(&mut app_mcp, MouseEventKind::Up(MouseButton::Left), 30, 3);
    assert_eq!(
        app_mcp.clipboard.take().as_deref(),
        Some("mcp result 1\nmcp result 2")
    );
}

#[test]
fn incremental_state_patch_preserves_prefix_message_block_allocations() {
    let mut app = app();
    let initial_items: Vec<ConversationItem> = (0..20)
        .flat_map(|turn| {
            [
                item("user", &format!("question number {turn} with unique text")),
                item(
                    "assistant",
                    &format!("answer number {turn} with **markdown** formatting"),
                ),
            ]
        })
        .collect();
    let mut first_state = app.state.clone();
    first_state.items = initial_items;
    app.update(crate::ui::Update::State(first_state));

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| render::render(f, &mut app)).unwrap();
    assert_eq!(app.cache.blocks.len(), 40);

    let before_ptrs: Vec<(usize, usize)> = app
        .cache
        .blocks
        .iter()
        .map(|block| {
            (
                block.item.text.as_ptr() as usize,
                block.body.lines.as_ptr() as usize,
            )
        })
        .collect();

    // Deliver a tail-only patch appending item #40 (`items_patch_from = Some(40)`).
    let mut delta_state = app.state.clone();
    delta_state.busy = true;
    delta_state.items_patch_from = Some(40);
    delta_state.items = vec![item("assistant", "streaming tail chunk 1")];
    app.update(crate::ui::Update::State(delta_state));
    terminal.draw(|f| render::render(f, &mut app)).unwrap();

    assert_eq!(app.state.items.len(), 41);
    assert_eq!(app.cache.blocks.len(), 41);
    for (idx, &(text_ptr, lines_ptr)) in before_ptrs.iter().enumerate() {
        assert_eq!(
            app.cache.blocks[idx].item.text.as_ptr() as usize,
            text_ptr,
            "historical ConversationItem {idx} was unexpectedly cloned"
        );
        assert_eq!(
            app.cache.blocks[idx].body.lines.as_ptr() as usize,
            lines_ptr,
            "historical MessageBlock {idx} was unexpectedly re-rendered"
        );
    }

    // Mutate only item #40 via another tail-only patch (`items_patch_from = Some(40)`).
    let mut update_tail = app.state.clone();
    update_tail.items_patch_from = Some(40);
    update_tail.items = vec![item("assistant", "streaming tail chunk 1 + chunk 2")];
    app.update(crate::ui::Update::State(update_tail));
    terminal.draw(|f| render::render(f, &mut app)).unwrap();

    assert_eq!(app.cache.blocks.len(), 41);
    assert_eq!(app.state.items[40].text, "streaming tail chunk 1 + chunk 2");
    for (idx, &(text_ptr, lines_ptr)) in before_ptrs.iter().enumerate() {
        assert_eq!(
            app.cache.blocks[idx].item.text.as_ptr() as usize,
            text_ptr,
            "historical ConversationItem {idx} changed on streaming tail update"
        );
        assert_eq!(
            app.cache.blocks[idx].body.lines.as_ptr() as usize,
            lines_ptr,
            "historical MessageBlock {idx} re-rendered on streaming tail update"
        );
    }
}
