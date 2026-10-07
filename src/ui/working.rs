use super::{display, theme::Theme};
use crate::protocol::{AgentState, ItemKind};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

const FRAME_MS: u64 = 100;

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
    started_at: u64,
    aborted: bool,
}

impl Default for Working {
    fn default() -> Self {
        Self {
            verb: rand::random_range(0..VERBS.len()),
            started_at: display::now_ms(),
            aborted: false,
        }
    }
}

impl Working {
    pub(super) fn begin(&mut self, now: u64) {
        self.started_at = now;
        self.aborted = false;
    }

    pub(super) fn abort(&mut self) {
        self.aborted = true;
    }

    pub(super) fn is_aborted(&self) -> bool {
        self.aborted
    }

    pub(super) fn observe(&mut self, previous: &AgentState, next: &AgentState) {
        // Change once per message, not on every streamed token or tool output update.
        let new_message = next.items.iter().enumerate().any(|(index, item)| {
            matches!(
                item.kind,
                ItemKind::Thinking | ItemKind::Assistant | ItemKind::ToolCall
            ) && previous.items.get(index).is_none_or(|old| {
                old.kind != item.kind || (old.text.is_empty() && !item.text.is_empty())
            })
        });
        if (!previous.busy && next.busy) || new_message {
            self.verb = (self.verb + rand::random_range(1..VERBS.len())) % VERBS.len();
        }
        if !previous.busy && next.busy {
            // Every turn restarts both animations from the spinner's first frame.
            self.begin(display::now_ms());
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
    fn changes_verbs_only_on_new_messages() {
        let mut working = Working::default();
        let mut state = app().state;
        state.busy = true;
        let mut next = state.clone();
        next.items.push(
            serde_json::from_value(serde_json::json!({
                "kind": "thinking", "text": "thought"
            }))
            .unwrap(),
        );
        let before = working.verb;
        working.observe(&state, &next);
        assert_ne!(working.verb, before);
        let before = working.verb;
        state = next.clone();
        next.items[0].text.push_str(" more tokens");
        working.observe(&state, &next);
        assert_eq!(working.verb, before);
        assert!(working.label(0).ends_with("..."));
    }
}
