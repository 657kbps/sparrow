//! The `@` file-mention menu: typing `@` lists folders and files of the working
//! directory, and further text searches the tree for matches. The chrome, key
//! handling and popup placement mirror the slash menu; entries come from a
//! bounded filesystem walk instead of a static catalog.
use super::{App, HORIZONTAL_PADDING, Screen, candidate_menu::CandidateMenu};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Hidden entries and heavyweight build or dependency trees never appear.
const NOISE: &[&str] = &["target", "node_modules"];
/// Bounds the amount of work performed by a background search.
const VISIT_LIMIT: usize = 50_000;
const MATCH_LIMIT: usize = 200;
/// The name column never shrinks below this, even in tiny terminals.
const MIN_NAME_WIDTH: usize = 5;

/// One candidate row: a folder or file below the working directory.
#[derive(Clone)]
struct Entry {
    /// Path relative to the working directory, always with `/` separators.
    path: String,
    dir: bool,
}

impl Entry {
    /// The leaf name; folders carry a trailing slash.
    fn name(&self) -> String {
        let leaf = self
            .path
            .rsplit_once('/')
            .map_or(self.path.as_str(), |(_, leaf)| leaf);
        if self.dir {
            format!("{leaf}/")
        } else {
            leaf.to_owned()
        }
    }

    /// The folder containing the entry, empty for direct children of the cwd.
    fn parent(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(parent, _)| parent)
    }
}

/// Each search owns its result channel: dropping it makes stale results
/// impossible to apply, even if a filesystem call is still in progress.
struct Search {
    result: mpsc::Receiver<Vec<Entry>>,
    cancelled: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Search {
    fn start(root: String, query: String) -> Self {
        let (sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let task = tokio::task::spawn_blocking(move || {
            let found = entries(Path::new(&root), &query, &stop);
            let _ = sender.send(found);
        });
        Self {
            result,
            cancelled,
            task,
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        // Abort queued work; running walks stop at their next cancellation check.
        self.task.abort();
    }
}

/// A completed folder can contain whitespace. Remember its literal prefix
/// rather than interpreting that whitespace as the start of another word.
struct CompletedFolder {
    row: usize,
    before: String,
    path: String,
}

impl CompletedFolder {
    fn query(&self, editor: &ratatui_textarea::TextArea<'_>) -> Option<String> {
        let ratatui_textarea::DataCursor(row, col) = editor.cursor();
        if row != self.row {
            return None;
        }
        let line = editor.lines().get(row)?;
        if line.chars().nth(col).is_some_and(|c| !c.is_whitespace()) {
            return None;
        }
        let before: String = line.chars().take(col).collect();
        let query = before.strip_prefix(&self.before)?;
        let suffix = query.strip_prefix(&self.path)?;
        if suffix.chars().any(char::is_whitespace) {
            return None;
        }
        Some(query.to_owned())
    }
}

#[derive(Default)]
pub(super) struct Menu {
    /// The `@` query under the cursor, `Some("")` for a bare `@`.
    query: Option<String>,
    /// Working directory the entries were collected from.
    root: String,
    entries: Vec<Entry>,
    search: Option<Search>,
    completed_folder: Option<CompletedFolder>,
    selected: usize,
    /// Index of the first entry the viewport shows. Paging moves the viewport
    /// itself, so the selection can leave its row; arrows pull it back with
    /// minimum movement.
    scroll: usize,
    /// Entry rows the viewport last showed; the PageUp/PageDown step.
    rows: usize,
    dismissed: bool,
}

impl Menu {
    pub fn sync(&mut self, editor: &ratatui_textarea::TextArea<'_>, root: &str) {
        if root != self.root {
            self.completed_folder = None;
        }
        let completed = self
            .completed_folder
            .as_ref()
            .and_then(|folder| folder.query(editor));
        if completed.is_none() {
            self.completed_folder = None;
        }
        let query = completed.or_else(|| token_query(editor));
        if query != self.query || root != self.root {
            self.search = None;
            self.query = query.clone();
            self.root = root.to_owned();
            self.selected = 0;
            self.scroll = 0;
            self.dismissed = false;
            self.entries.clear();
            self.search = query.map(|query| Search::start(root.to_owned(), query));
        }
        if let Some(search) = &self.search {
            match search.result.try_recv() {
                Ok(entries) => {
                    self.entries = entries;
                    self.search = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.search = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    #[cfg(test)]
    pub(super) fn searching(&self) -> bool {
        self.search.is_some()
    }

    fn candidates(&self) -> &[Entry] {
        if self.dismissed { &[] } else { &self.entries }
    }

    /// Width of the shared name column: the longest leaf name plus a gap, capped
    /// at half the row so long names truncate instead of crowding out the parent.
    fn name_width(&self, row: usize) -> usize {
        let desired = self
            .candidates()
            .iter()
            .map(|entry| entry.name().width())
            .max()
            .unwrap_or(0)
            .saturating_add(2);
        let cap = (row / 2).max(MIN_NAME_WIDTH);
        desired.clamp(MIN_NAME_WIDTH, cap)
    }

    /// Bottom-anchored inside the region: the popup ends at the input panel and
    /// overlays the working band as its own layer, like the slash menu.
    pub fn area(&self, region: Rect) -> Rect {
        let height = CandidateMenu::height(self.candidates().len()).min(region.height);
        Rect::new(
            region.x,
            region.bottom().saturating_sub(height),
            region.width,
            height,
        )
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        let menu = CandidateMenu::draw(frame, area);
        let rows = usize::from(menu.rows.height);
        self.rows = rows;
        self.scroll =
            super::paging::follow(self.selected, self.scroll, rows, self.candidates().len());
        let offset = self.scroll;
        let entries = self.candidates();
        let row_width = usize::from(menu.rows.width.saturating_sub(HORIZONTAL_PADDING * 2));
        let name_width = self.name_width(row_width);
        let parent_width = row_width.saturating_sub(name_width);
        for (index, entry) in entries.iter().enumerate().skip(offset).take(rows) {
            let Some(row) = menu.row(frame, index - offset, index == self.selected) else {
                continue;
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(pad_name(&entry.name(), name_width), row.primary),
                    Span::styled(fit_tail(entry.parent(), parent_width), row.secondary),
                ])),
                row.content,
            );
        }
    }
}

/// The `@` token under the cursor. The `@` must start a whitespace-delimited
/// token and the cursor must sit at the token's end, so completing never eats
/// text the user is still editing.
fn token_query(editor: &ratatui_textarea::TextArea<'_>) -> Option<String> {
    let ratatui_textarea::DataCursor(row, col) = editor.cursor();
    let line = editor.lines().get(row)?;
    if line.chars().nth(col).is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let before: String = line.chars().take(col).collect();
    let token = before
        .rsplit_once(char::is_whitespace)
        .map_or(before.as_str(), |(_, tail)| tail);
    token.strip_prefix('@').map(str::to_owned)
}

/// A bare `@` lists the working directory; any text searches the whole tree.
/// Matches rank path prefixes first, then folders before files, then plain
/// alphabetical order.
fn entries(root: &Path, query: &str, cancelled: &AtomicBool) -> Vec<Entry> {
    if cancelled.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let query = query.to_lowercase();
    let mut found = if query.is_empty() {
        list(root, cancelled)
    } else {
        deep(root, &query, cancelled)
    };
    if cancelled.load(Ordering::Relaxed) {
        return Vec::new();
    }
    found.sort_by_cached_key(|entry| {
        let lower = entry.path.to_lowercase();
        (
            u8::from(!lower.starts_with(&query)),
            u8::from(!entry.dir),
            lower,
            entry.path.clone(),
        )
    });
    found.truncate(MATCH_LIMIT);
    found
}

fn list(root: &Path, cancelled: &AtomicBool) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    read.flatten()
        .take_while(|_| !cancelled.load(Ordering::Relaxed))
        .filter_map(|item| {
            let name = item.file_name().to_string_lossy().into_owned();
            listed(&name).then(|| Entry {
                dir: item.file_type().is_ok_and(|kind| kind.is_dir()),
                path: name,
            })
        })
        .collect()
}

/// Depth-first search below the working directory. Symlinks are never followed
/// (a link is only ever a file entry), so the walk cannot loop.
fn deep(root: &Path, query: &str, cancelled: &AtomicBool) -> Vec<Entry> {
    let mut found = Vec::new();
    let mut visits = 0;
    let mut pending = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        if cancelled.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in read.flatten() {
            visits += 1;
            if visits > VISIT_LIMIT || cancelled.load(Ordering::Relaxed) {
                return found;
            }
            let name = item.file_name().to_string_lossy().into_owned();
            if !listed(&name) {
                continue;
            }
            let folder = item.file_type().is_ok_and(|kind| kind.is_dir());
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if path.to_lowercase().contains(query) {
                found.push(Entry {
                    path: path.clone(),
                    dir: folder,
                });
            }
            if folder {
                pending.push((dir.join(&name), path));
            }
        }
    }
    found
}

fn listed(name: &str) -> bool {
    !name.starts_with('.') && !NOISE.contains(&name)
}

/// Renders a leaf name inside the name column, truncating with an ellipsis.
fn pad_name(name: &str, column: usize) -> String {
    let mut padded = super::slash::fit_name(name, column);
    padded.push_str(&" ".repeat(column.saturating_sub(padded.width())));
    padded
}

/// Keeps the end of a parent path visible: a leading ellipsis marks the cut.
fn fit_tail(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let budget = width.saturating_sub(1);
    let mut start = text.len();
    let mut used = 0;
    for (index, character) in text.char_indices().rev() {
        let cell = character.width().unwrap_or(0);
        if used + cell > budget {
            break;
        }
        used += cell;
        start = index;
    }
    format!("…{}", &text[start..])
}

pub(super) fn sync(app: &mut App) {
    app.mention.sync(&app.editor, &app.state.cwd);
}

pub(super) fn visible(app: &App) -> bool {
    matches!(app.screen, Screen::Conversation)
        && app.state.permission_request.is_none()
        && !app.input_pending()
}

pub(super) fn popup(app: &App) -> Rect {
    if visible(app) {
        app.mention.area(app.menu_region)
    } else {
        Rect::default()
    }
}

/// Returns true when the menu consumes the key. Enter still uses the normal
/// submission path, with the selected path spliced into the draft first.
pub(super) fn handle(app: &mut App, key: KeyEvent) -> bool {
    sync(app);
    if !visible(app) || !key.modifiers.is_empty() {
        return false;
    }
    if app.mention.search.is_some() {
        match key.code {
            KeyCode::Esc => {
                app.mention.search = None;
                app.mention.dismissed = true;
                return true;
            }
            // Wait for current candidates rather than inserting a tab,
            // submitting an uncompleted token, or navigating input history.
            KeyCode::Tab
            | KeyCode::Enter
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown => {
                return true;
            }
            _ => {}
        }
    }
    let count = app.mention.candidates().len();
    if count == 0 {
        return false;
    }
    // Restored input can shrink the list while the menu is open.
    app.mention.selected = app.mention.selected.min(count - 1);
    match key.code {
        KeyCode::Up => app.mention.selected = (app.mention.selected + count - 1) % count,
        KeyCode::Down => app.mention.selected = (app.mention.selected + 1) % count,
        // Like the session list, and never the message viewport behind the menu.
        KeyCode::PageUp | KeyCode::PageDown => {
            let (selected, scroll) = super::paging::page(
                app.mention.selected,
                app.mention.scroll,
                app.mention.rows,
                count,
                key.code == KeyCode::PageDown,
            );
            app.mention.selected = selected;
            app.mention.scroll = scroll;
        }
        KeyCode::Esc => app.mention.dismissed = true,
        KeyCode::Tab | KeyCode::Enter => {
            let entry = app.mention.candidates()[app.mention.selected].clone();
            complete(app, &entry);
            return key.code == KeyCode::Tab;
        }
        _ => return false,
    }
    true
}

/// Splice the `@query` before the cursor into `@path`. Folders end in a slash
/// and keep the menu open for drilling into them; files close the token with a
/// space so the mention never merges with following words.
fn complete(app: &mut App, entry: &Entry) {
    let query = app.mention.query.as_deref().unwrap_or_default();
    let ratatui_textarea::DataCursor(row, col) = app.editor.cursor();
    let following = app
        .editor
        .lines()
        .get(row)
        .and_then(|line| line.chars().nth(col));
    let suffix = if entry.dir {
        "/"
    } else if following.is_some_and(|c| c.is_whitespace()) {
        ""
    } else {
        " "
    };
    let query_chars = query.chars().count();
    app.mention.completed_folder = entry.dir.then(|| CompletedFolder {
        row,
        before: app.editor.lines()[row]
            .chars()
            .take(col - query_chars)
            .collect(),
        path: format!("{}/", entry.path),
    });
    app.editor
        .replace_before_cursor(query_chars, &format!("{}{suffix}", entry.path));
    app.input_history.reset();
    sync(app);
    if !entry.dir {
        app.mention.dismissed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui_textarea::{CursorMove, TextArea};

    fn editor_at(text: &str, back: usize) -> TextArea<'static> {
        let mut area = TextArea::default();
        area.insert_str(text);
        for _ in 0..back {
            area.move_cursor(CursorMove::Back);
        }
        area
    }

    #[test]
    fn query_needs_an_at_token_that_ends_at_the_cursor() {
        assert_eq!(token_query(&editor_at("@", 0)).as_deref(), Some(""));
        assert_eq!(token_query(&editor_at("@src", 0)).as_deref(), Some("src"));
        assert_eq!(
            token_query(&editor_at("see @src", 0)).as_deref(),
            Some("src")
        );
        assert_eq!(
            token_query(&editor_at("see @src rest", 5)).as_deref(),
            Some("src")
        );
        assert_eq!(
            token_query(&editor_at("@one @two", 0)).as_deref(),
            Some("two")
        );
        assert_eq!(
            token_query(&editor_at("first\n@se", 0)).as_deref(),
            Some("se")
        );
        // Mid-token cursors, plain words, emails and punctuation stay quiet.
        assert_eq!(token_query(&editor_at("@src", 1)), None);
        assert_eq!(token_query(&editor_at("plain", 0)), None);
        assert_eq!(token_query(&editor_at("user@example.com", 0)), None);
        assert_eq!(token_query(&editor_at("(@odd", 0)), None);
        assert_eq!(token_query(&editor_at("@a b", 0)), None);
        assert_eq!(token_query(&editor_at("@", 1)), None);
    }

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["docs", "src/deep", "notes"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        for file in [
            "readme.md",
            "src/main.rs",
            "src/deep/note.md",
            "notes/todo.txt",
        ] {
            std::fs::write(dir.path().join(file), "").unwrap();
        }
        dir
    }

    fn paths(root: &Path, query: &str) -> Vec<String> {
        entries(root, query, &AtomicBool::new(false))
            .into_iter()
            .map(|entry| entry.path)
            .collect()
    }

    #[test]
    fn listing_puts_folders_before_files_in_alphabetical_order() {
        let dir = tree();
        assert_eq!(paths(dir.path(), ""), ["docs", "notes", "src", "readme.md"]);
    }

    #[test]
    fn search_is_deep_case_insensitive_and_ranks_path_prefixes_first() {
        let dir = tree();
        let expected = ["notes", "notes/todo.txt", "src/deep/note.md"];
        assert_eq!(paths(dir.path(), "note"), expected);
        assert_eq!(paths(dir.path(), "NOTE"), expected);
        assert_eq!(paths(dir.path(), "deep"), ["src/deep", "src/deep/note.md"]);
    }

    #[test]
    fn search_skips_hidden_and_build_directories() {
        let dir = tree();
        for folder in [".git/refs", "node_modules/pkg", "target/debug"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        for file in [".git/config", ".env", "node_modules/pkg/index.js"] {
            std::fs::write(dir.path().join(file), "").unwrap();
        }
        assert!(paths(dir.path(), "index").is_empty());
        assert!(paths(dir.path(), "config").is_empty());
        assert_eq!(paths(dir.path(), "env"), Vec::<String>::new());
        assert_eq!(paths(dir.path(), "lib"), Vec::<String>::new());
    }

    fn blocked_search() -> (Search, mpsc::Sender<()>) {
        let (sender, result) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let (started, ready) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let task = tokio::task::spawn_blocking(move || {
            // Model a filesystem call which cannot be interrupted. Dropping
            // the gate sender also releases the worker if an assertion fails.
            let _ = started.send(());
            let _ = gate.recv();
            let _ = sender.send(vec![Entry {
                path: "stale".into(),
                dir: false,
            }]);
        });
        ready.recv().unwrap();
        (
            Search {
                result,
                cancelled,
                task,
            },
            release,
        )
    }

    #[tokio::test]
    async fn pending_search_does_not_block_rendering_typing_or_escape() {
        use crossterm::event::{Event, KeyModifiers};
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = crate::ui::render_test::app();
        app.editor.insert_str("@old");
        app.state.busy = true;
        let (search, release) = blocked_search();
        let cancelled = search.cancelled.clone();
        app.mention = Menu {
            query: Some("old".into()),
            root: app.state.cwd.clone(),
            search: Some(search),
            ..Menu::default()
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::render::render(frame, &mut app))
            .unwrap();
        assert!(app.mention.searching());
        assert!(!app.handle(
            Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            &tx
        ));
        assert_eq!(app.editor.lines(), &["@old"]);
        assert!(!app.handle(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &tx
        ));
        assert!(rx.try_recv().is_err());
        assert!(!app.handle(
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            &tx
        ));
        assert!(cancelled.load(Ordering::Relaxed));
        assert!(!app.mention.searching());
        drop(release);
        sync(&mut app);
        assert!(app.mention.candidates().is_empty());
        assert!(rx.try_recv().is_err()); // Escape dismisses search, not generation.
        assert!(!app.handle(
            Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            &tx
        ));
        assert_eq!(app.editor.lines(), &["@oldx"]);
    }

    #[tokio::test]
    async fn typing_a_new_query_cancels_pending_work() {
        use crossterm::event::{Event, KeyModifiers};
        let dir = tree();
        let mut app = crate::ui::render_test::app();
        app.state.cwd = dir.path().to_string_lossy().into_owned();
        app.editor.insert_str("@old");
        let (search, release) = blocked_search();
        let cancelled = search.cancelled.clone();
        app.mention = Menu {
            query: Some("old".into()),
            root: app.state.cwd.clone(),
            search: Some(search),
            ..Menu::default()
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        assert!(!app.handle(
            Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            &tx
        ));
        assert_eq!(app.editor.lines(), &["@oldx"]);
        sync(&mut app);
        assert!(cancelled.load(Ordering::Relaxed));
        assert_eq!(app.mention.query.as_deref(), Some("oldx"));
        drop(release);
        // Leaving the mention altogether must also cancel its replacement search.
        app.editor = crate::ui::input::draft();
        app.editor.insert_str("plain");
        sync(&mut app);
        assert!(!app.mention.searching());
        assert!(app.mention.candidates().is_empty());
    }

    #[tokio::test]
    async fn changing_query_or_root_discards_old_search_results() {
        let first = tree();
        let second = tempfile::tempdir().unwrap();
        std::fs::write(second.path().join("old-replacement.txt"), "").unwrap();
        for change_root in [false, true] {
            let (search, release) = blocked_search();
            let cancelled = search.cancelled.clone();
            let mut menu = Menu {
                query: Some("old".into()),
                root: first.path().to_string_lossy().into_owned(),
                search: Some(search),
                ..Menu::default()
            };
            let (root, query, expected) = if change_root {
                (second.path(), "old", "old-replacement.txt")
            } else {
                (first.path(), "main", "src/main.rs")
            };
            menu.sync(&editor_at(&format!("@{query}"), 0), &root.to_string_lossy());
            assert!(cancelled.load(Ordering::Relaxed));
            drop(release);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while menu.searching() {
                assert!(std::time::Instant::now() < deadline);
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                menu.sync(&editor_at(&format!("@{query}"), 0), &root.to_string_lossy());
            }
            assert_eq!(menu.candidates().len(), 1);
            assert_eq!(menu.candidates()[0].path, expected);
        }
    }

    #[test]
    fn cancelled_walks_produce_no_candidates() {
        let dir = tree();
        let cancelled = AtomicBool::new(true);
        assert!(entries(dir.path(), "", &cancelled).is_empty());
        assert!(entries(dir.path(), "src", &cancelled).is_empty());
    }

    #[test]
    fn tail_truncation_keeps_the_end_of_a_path() {
        assert_eq!(fit_tail("src/deep", 8), "src/deep");
        assert_eq!(fit_tail("src/deep/nested", 8), "…/nested");
        assert_eq!(fit_tail("abc", 1), "…");
        assert_eq!(fit_tail("abc", 0), "");
    }
}
