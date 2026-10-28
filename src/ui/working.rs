use super::{display, theme::Theme};
use crate::protocol::{AgentState, ItemKind};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

const FRAME_MS: u64 = 100;
/// The shortest time a working status stays on screen before a message may
/// switch it; anything faster would read as flicker.
const MIN_SHOW_MS: u64 = 2_000;
/// The longest: a status that outlives it takes a new verb on the redraw tick,
/// so a single long message keeps the row moving as well.
const MAX_SHOW_MS: u64 = 30_000;

const VERBS: &[&str] = &[
    "Accomplishing",
    "Actioning",
    "Actualizing",
    "Architecting",
    "Baking",
    "Beaming",
    "Beboppin'",
    "Befuddling",
    "Billowing",
    "Blanching",
    "Bloviating",
    "Boogieing",
    "Boondoggling",
    "Booping",
    "Bootstrapping",
    "Brewing",
    "Bunning",
    "Burrowing",
    "Calculating",
    "Canoodling",
    "Caramelizing",
    "Cascading",
    "Catapulting",
    "Cerebrating",
    "Channeling",
    "Channelling",
    "Choreographing",
    "Churning",
    "Coalescing",
    "Cogitating",
    "Combobulating",
    "Composing",
    "Computing",
    "Concocting",
    "Considering",
    "Contemplating",
    "Cooking",
    "Crafting",
    "Creating",
    "Crunching",
    "Crystallizing",
    "Cultivating",
    "Deciphering",
    "Deliberating",
    "Determining",
    "Dilly-dallying",
    "Discombobulating",
    "Doing",
    "Doodling",
    "Drizzling",
    "Ebbing",
    "Effecting",
    "Elucidating",
    "Embellishing",
    "Enchanting",
    "Envisioning",
    "Evaporating",
    "Fermenting",
    "Fiddle-faddling",
    "Finagling",
    "Flambéing",
    "Flibbertigibbeting",
    "Flowing",
    "Flummoxing",
    "Fluttering",
    "Flying",
    "Forging",
    "Forming",
    "Frolicking",
    "Frosting",
    "Gallivanting",
    "Galloping",
    "Garnishing",
    "Generating",
    "Gesticulating",
    "Germinating",
    "Gitifying",
    "Grooving",
    "Gusting",
    "Harmonizing",
    "Hashing",
    "Hatching",
    "Herding",
    "Honking",
    "Hullaballooing",
    "Hyperspacing",
    "Ideating",
    "Imagining",
    "Improvising",
    "Incubating",
    "Inferring",
    "Infusing",
    "Ionizing",
    "Jitterbugging",
    "Julienning",
    "Kneading",
    "Leavening",
    "Levitating",
    "Lollygagging",
    "Manifesting",
    "Marinating",
    "Meandering",
    "Metamorphosing",
    "Misting",
    "Moonwalking",
    "Moseying",
    "Mulling",
    "Mustering",
    "Musing",
    "Nebulizing",
    "Nesting",
    "Newspapering",
    "Noodling",
    "Nucleating",
    "Orbiting",
    "Orchestrating",
    "Osmosing",
    "Perambulating",
    "Percolating",
    "Perusing",
    "Philosophising",
    "Photosynthesizing",
    "Pollinating",
    "Pondering",
    "Pontificating",
    "Pouncing",
    "Precipitating",
    "Prestidigitating",
    "Processing",
    "Proofing",
    "Propagating",
    "Puttering",
    "Puzzling",
    "Quantumizing",
    "Razzle-dazzling",
    "Razzmatazzing",
    "Recombobulating",
    "Reticulating",
    "Roosting",
    "Ruminating",
    "Sautéing",
    "Scampering",
    "Schlepping",
    "Scurrying",
    "Seasoning",
    "Shenaniganing",
    "Shimmying",
    "Simmering",
    "Skedaddling",
    "Sketching",
    "Slithering",
    "Smooshing",
    "Sock-hopping",
    "Spelunking",
    "Spinning",
    "Sprouting",
    "Stewing",
    "Sublimating",
    "Swirling",
    "Swooping",
    "Symbioting",
    "Synthesizing",
    "Tempering",
    "Thundering",
    "Tinkering",
    "Tomfoolering",
    "Topsy-turvying",
    "Transfiguring",
    "Transmuting",
    "Twisting",
    "Undulating",
    "Unfurling",
    "Unravelling",
    "Vibing",
    "Waddling",
    "Wandering",
    "Warping",
    "Whatchamacalliting",
    "Whirlpooling",
    "Whirring",
    "Whisking",
    "Wibbling",
    "Working",
    "Wrangling",
    "Zesting",
    "Zigzagging",
];

pub(super) struct Working {
    verb: usize,
    /// When the current turn's animations started; the spinner and the sweep
    /// replay from their first frame.
    started_at: u64,
    /// When the current verb went on screen, or when the user's message last
    /// restarted its window: both switching rules measure from here.
    verb_since: u64,
    aborted: bool,
}

impl Default for Working {
    fn default() -> Self {
        let now = display::now_ms();
        Self {
            verb: rand::random_range(0..VERBS.len()),
            started_at: now,
            verb_since: now,
            aborted: false,
        }
    }
}

impl Working {
    /// Start a turn, or the session the band is attached to. The animations
    /// replay from their first frame, and the message that starts the turn
    /// restarts the switching window: the status changes right away unless the
    /// current one has not been shown for its minimum yet.
    pub(super) fn begin(&mut self, now: u64) {
        self.started_at = now;
        self.aborted = false;
        self.switch(now);
        // The window restarts here even when the verb stays, so the next switch
        // is measured from the message that just started the turn.
        self.verb_since = now;
    }

    pub(super) fn abort(&mut self) {
        self.aborted = true;
    }

    pub(super) fn is_aborted(&self) -> bool {
        self.aborted
    }

    /// Take the next verb, keeping the current one until it has been on screen
    /// for at least [`MIN_SHOW_MS`].
    fn switch(&mut self, now: u64) {
        if now.saturating_sub(self.verb_since) < MIN_SHOW_MS {
            return;
        }
        self.verb = (self.verb + rand::random_range(1..VERBS.len())) % VERBS.len();
        self.verb_since = now;
    }

    /// Driven by the redraw tick: a status that outlives [`MAX_SHOW_MS`] takes a
    /// new verb even when no message arrives.
    pub(super) fn tick(&mut self, now: u64, running: bool) {
        if running && now.saturating_sub(self.verb_since) >= MAX_SHOW_MS {
            self.switch(now);
        }
    }

    #[cfg(test)]
    pub(super) fn observe(&mut self, previous: &AgentState, next: &AgentState, now: u64) {
        self.observe_from(previous.busy, &previous.items, next, 0, now);
    }

    pub(super) fn observe_from(
        &mut self,
        previous_busy: bool,
        previous_tail: &[crate::protocol::ConversationItem],
        next: &AgentState,
        from: usize,
        now: u64,
    ) {
        if !previous_busy && next.busy {
            // Every turn restarts both animations from the spinner's first frame.
            self.begin(now);
            return;
        }
        // Change once per message, not on every streamed token or tool output update.
        let new_message = next.items[from..].iter().enumerate().any(|(offset, item)| {
            matches!(
                item.kind,
                ItemKind::Thinking | ItemKind::Assistant | ItemKind::ToolCall
            ) && previous_tail.get(offset).is_none_or(|old| {
                old.kind != item.kind || (old.text.is_empty() && !item.text.is_empty())
            })
        });
        if new_message {
            self.switch(now);
        }
    }

    pub(super) fn label(&self, now: u64) -> String {
        format!(
            "{} {}...",
            spinner(now.saturating_sub(self.started_at)),
            VERBS[self.verb]
        )
    }

    pub(super) fn line(&self, now: u64) -> Line<'static> {
        if self.aborted {
            return Line::styled("x Aborted", Theme::warning());
        }
        let label = self.label(now);
        let count = label.graphemes(true).count();
        // This sweep always runs left to right, independently of the spinner's
        // alternating direction. Graphemes keep accented verbs intact.
        let highlighted = (now.saturating_sub(self.started_at) / FRAME_MS % count as u64) as usize;
        Line::from(
            label
                .graphemes(true)
                .enumerate()
                .map(|(index, character)| {
                    // The highlighted cell keeps the normal text color; because
                    // the rest stays gray, it reads as a brighter moving cursor.
                    Span::styled(
                        character.to_owned(),
                        if index == highlighted {
                            Theme::text()
                        } else {
                            Theme::muted()
                        },
                    )
                })
                .collect::<Vec<_>>(),
        )
    }
}

pub(super) fn spinner(elapsed: u64) -> &'static str {
    const FRAMES: [&str; 6] = ["·", "✢", "✳", "✶", "✻", "✽"];
    let step = (elapsed / FRAME_MS % (FRAMES.len() * 2) as u64) as usize;
    let index = if step < FRAMES.len() {
        step
    } else {
        FRAMES.len() * 2 - 1 - step
    };
    FRAMES[index]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::render_test::app;

    #[test]
    fn verbs_never_reuse_thinking_labels_and_include_flying() {
        assert!(VERBS.contains(&"Flying"));
        assert!(!VERBS.contains(&"Thinking"));
        assert!(!VERBS.contains(&"Clauding"));
    }

    #[test]
    fn spinner_alternates_every_hundred_ms_and_repeats_the_endpoints() {
        let frames = ["·", "✢", "✳", "✶", "✻", "✽", "✽", "✻", "✶", "✳", "✢", "·"];
        for index in 0..36 {
            let elapsed = index * FRAME_MS;
            assert_eq!(spinner(elapsed), frames[index as usize % frames.len()]);
            assert_eq!(spinner(elapsed + 99), spinner(elapsed));
        }
    }

    #[test]
    fn highlight_sweeps_left_to_right_including_the_spinner_and_unicode_verbs() {
        let mut working = Working {
            verb: VERBS.iter().position(|verb| *verb == "Flambéing").unwrap(),
            ..Working::default()
        };
        working.begin(1_000);
        let count = working.label(1_000).graphemes(true).count();
        for index in 0..count * 2 {
            let now = 1_000 + index as u64 * FRAME_MS;
            let line = working.line(now);
            assert_eq!(line.to_string(), working.label(now));
            assert_eq!(line.spans.len(), count);
            for (offset, span) in line.spans.iter().enumerate() {
                assert_eq!(
                    span.style,
                    if offset == index % count {
                        Theme::text()
                    } else {
                        Theme::muted()
                    }
                );
            }
            assert_eq!(working.line(now + 99), line);
        }
        working.abort();
        assert_eq!(working.line(99_000).to_string(), "x Aborted");
        assert_eq!(working.line(99_000).style, Theme::warning());
        working.begin(100_000);
        assert!(!working.is_aborted());
        assert!(working.label(100_000).starts_with("· "));
        assert_eq!(working.line(100_000).spans[0].style, Theme::text());
    }

    #[test]
    fn new_messages_take_a_new_verb_only_after_the_minimum_display_time() {
        let mut working = Working::default();
        working.begin(10_000);
        let verb = working.verb;
        let mut state = app().state;
        state.busy = true;
        let mut next = state.clone();
        next.items.push(
            serde_json::from_value(serde_json::json!({
                "kind": "thinking", "text": "thought"
            }))
            .unwrap(),
        );
        // A message inside the minimum leaves the current verb on screen.
        working.observe(&state, &next, 11_000);
        assert_eq!(working.verb, verb);
        // Streamed tokens never switch it, even once the minimum has passed.
        state = next.clone();
        next.items[0].text.push_str(" more tokens");
        working.observe(&state, &next, 12_000);
        assert_eq!(working.verb, verb);
        assert!(working.label(0).ends_with("..."));
        // The next message of the turn does.
        state = next.clone();
        next.items.push(
            serde_json::from_value(serde_json::json!({
                "kind": "toolCall", "text": "ls"
            }))
            .unwrap(),
        );
        working.observe(&state, &next, 12_001);
        assert_ne!(working.verb, verb);
    }

    #[test]
    fn a_status_that_outlives_its_maximum_takes_a_new_verb_on_the_tick() {
        let mut working = Working::default();
        working.begin(10_000);
        let verb = working.verb;
        working.tick(10_000 + MAX_SHOW_MS - 1, true);
        assert_eq!(working.verb, verb);
        working.tick(10_000 + MAX_SHOW_MS, true);
        assert_ne!(working.verb, verb);
        // The rotation itself opens a fresh window.
        let verb = working.verb;
        working.tick(10_000 + 2 * MAX_SHOW_MS - 1, true);
        assert_eq!(working.verb, verb);
        // A row that is not running keeps its verb however long it is hidden.
        working.tick(10_000 + 3 * MAX_SHOW_MS, false);
        assert_eq!(working.verb, verb);
    }

    #[test]
    fn a_turn_start_switches_a_stale_verb_and_restarts_the_window() {
        let mut working = Working::default();
        working.begin(10_000);
        let stale = working.verb;
        // A user message long after the last switch takes a new verb.
        working.begin(10_000 + MAX_SHOW_MS);
        let verb = working.verb;
        assert_ne!(verb, stale);
        // The acknowledgement of that turn arrives right after it and must not
        // switch a second time.
        let mut idle = app().state;
        idle.busy = false;
        let mut running = idle.clone();
        running.busy = true;
        working.observe(&idle, &running, 10_000 + MAX_SHOW_MS + 50);
        assert_eq!(working.verb, verb);
        // The row replays the spinner from the frame the acknowledgement set.
        assert!(working.label(10_000 + MAX_SHOW_MS + 50).starts_with("· "));
        // A message inside the minimum of the message that started the turn
        // leaves the verb alone...
        let mut next = running.clone();
        next.items.push(
            serde_json::from_value(serde_json::json!({
                "kind": "assistant", "text": "reply"
            }))
            .unwrap(),
        );
        working.observe(&running, &next, 10_000 + MAX_SHOW_MS + 1_000);
        assert_eq!(working.verb, verb);
        // ...and the next message after the window switches it.
        working.observe(&running, &next, 10_000 + MAX_SHOW_MS + 2_100);
        assert_ne!(working.verb, verb);
    }
}
