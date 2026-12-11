use ansi_to_tui::IntoText;
use console::strip_ansi_codes;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Position};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, List, ListItem, ListState};
use ratatui::{DefaultTerminal, Frame};
use std::io;

// Matches the lazygit theme: `#3b4261` borders and selected line background,
// blue titles; the rest are terminal-native ANSI indices.
const BORDER: Color = Color::Rgb(0x3b, 0x42, 0x61);
const TITLE: Color = Color::Blue;
const BRIGHT_GREEN: Color = Color::Indexed(10);
const RED: Color = Color::Indexed(9);
const BLUE: Color = Color::Indexed(12);

// Modified keys are shortcuts, never text.
const TYPING_BLOCKERS: KeyModifiers = KeyModifiers::CONTROL
    .union(KeyModifiers::ALT)
    .union(KeyModifiers::SUPER);

struct Match {
    index: usize,
    positions: Vec<u32>,
}

struct Picker<'a> {
    items: &'a [String],
    plain: Vec<String>,
    title: &'a str,
    query: String,
    matcher: Matcher,
    matches: Vec<Match>,
    selected: usize,
    offset: usize,
    page: usize,
}

// Fzf-style fuzzy match, best score first; ties keep the original order.
fn rank(matcher: &mut Matcher, plain: &[String], query: &str) -> Vec<Match> {
    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut buf = Vec::new();
    let mut scored: Vec<(u32, Match)> = plain
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let mut positions = Vec::new();
            let score = pattern.indices(Utf32Str::new(item, &mut buf), matcher, &mut positions)?;
            positions.sort_unstable();
            positions.dedup();
            Some((score, Match { index, positions }))
        })
        .collect();
    scored.sort_by_key(|(score, m)| (std::cmp::Reverse(*score), m.index));
    scored.into_iter().map(|(_, m)| m).collect()
}

// The end of the query that fits in `width` columns, so the cursor stays visible.
fn visible_tail(query: &str, width: usize) -> &str {
    let skip = query.chars().count().saturating_sub(width);
    let start = query
        .char_indices()
        .nth(skip)
        .map_or(query.len(), |(i, _)| i);
    &query[start..]
}

// Marks the matched characters (sorted char offsets), merging neighbours that
// share a style into one span.
fn highlight(text: Text<'static>, positions: &[u32]) -> Text<'static> {
    let hit = Style::new().fg(BLUE).add_modifier(Modifier::BOLD);
    let lines = text.lines.into_iter().map(|line| {
        let style = line.style;
        let mut offset = 0u32;
        let mut spans: Vec<Span> = Vec::new();
        for span in line.spans {
            let mut run = String::new();
            let mut run_matched = false;
            for c in span.content.chars() {
                let matched = positions.binary_search(&offset).is_ok();
                offset += 1;
                if matched != run_matched && !run.is_empty() {
                    spans.push(styled_run(&mut run, span.style, run_matched.then_some(hit)));
                }
                run_matched = matched;
                run.push(c);
            }
            if !run.is_empty() {
                spans.push(styled_run(&mut run, span.style, run_matched.then_some(hit)));
            }
        }
        Line::from(spans).style(style)
    });
    Text::from_iter(lines)
}

fn styled_run(run: &mut String, base: Style, hit: Option<Style>) -> Span<'static> {
    Span::styled(std::mem::take(run), hit.map_or(base, |hit| base.patch(hit)))
}

impl<'a> Picker<'a> {
    fn new(items: &'a [String], title: &'a str) -> Self {
        let plain: Vec<String> = items
            .iter()
            .map(|item| strip_ansi_codes(item).into_owned())
            .collect();
        let mut picker = Picker {
            items,
            matches: Vec::new(),
            plain,
            title,
            query: String::new(),
            matcher: Matcher::new(Config::DEFAULT),
            selected: 0,
            offset: 0,
            page: 10,
        };
        picker.refilter();
        picker
    }

    fn refilter(&mut self) {
        self.matches = rank(&mut self.matcher, &self.plain, &self.query);
        self.selected = 0;
        self.offset = 0;
    }

    fn move_selection(&mut self, delta: isize) {
        let last = self.matches.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
    }

    fn selected_item(&self) -> Option<String> {
        let index = self.matches.get(self.selected)?.index;
        Some(self.items[index].clone())
    }

    fn draw(&mut self, frame: &mut Frame) {
        let bordered = || {
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(BORDER)
        };
        let [search_area, results_area] =
            Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(frame.area());

        let search = bordered().title_top(Line::styled(
            format!(" {} ", self.title),
            Style::new().fg(TITLE).add_modifier(Modifier::BOLD),
        ));
        let prompt_area = search.inner(search_area);
        frame.render_widget(search, search_area);
        let query = visible_tail(&self.query, prompt_area.width.saturating_sub(2) as usize);
        let prompt = Line::from(vec!["> ".fg(RED).bold(), query.into()]);
        let cursor_x = prompt_area.x + prompt.width() as u16;
        frame.render_widget(prompt, prompt_area);
        frame.set_cursor_position(Position::new(cursor_x, prompt_area.y));

        let results = bordered().title_bottom(
            Line::styled(
                format!(" {}/{} ", self.matches.len(), self.items.len()),
                Style::new().fg(RED).add_modifier(Modifier::ITALIC),
            )
            .right_aligned(),
        );
        let list_area = results.inner(results_area);
        self.page = list_area.height.max(1) as usize;
        frame.render_widget(results, results_area);

        // Only the visible window is styled; scrolling is tracked by hand so the
        // list never needs every match as a row.
        let height = list_area.height.max(1) as usize;
        self.offset = self
            .offset
            .clamp((self.selected + 1).saturating_sub(height), self.selected);
        let rows: Vec<ListItem> = self
            .matches
            .iter()
            .skip(self.offset)
            .take(height)
            .map(|m| {
                let text = self.items[m.index]
                    .as_str()
                    .into_text()
                    .unwrap_or_else(|_| Text::raw(self.plain[m.index].clone()));
                ListItem::new(highlight(text, &m.positions))
            })
            .collect();
        let list = List::new(rows)
            .highlight_symbol("> ")
            .highlight_style(Style::new().fg(BRIGHT_GREEN).bg(BORDER));
        let mut state = ListState::default()
            .with_selected((!self.matches.is_empty()).then(|| self.selected - self.offset));
        frame.render_stateful_widget(list, list_area, &mut state);
    }

    // Returns Some(result) once the user has chosen or aborted; Enter without a
    // match keeps the picker open.
    fn handle_key(&mut self, key: KeyEvent) -> Option<Option<String>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter => return self.selected_item().map(Some),
            KeyCode::Esc => return Some(None),
            KeyCode::Char('c' | 'g') if ctrl => return Some(None),
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Char('p' | 'k') if ctrl => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Char('n' | 'j') if ctrl => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-(self.page as isize)),
            KeyCode::PageDown => self.move_selection(self.page as isize),
            KeyCode::Char('u') if ctrl => {
                self.query.clear();
                self.refilter();
            }
            KeyCode::Char('w') if ctrl => {
                self.query
                    .truncate(self.query.trim_end().rfind(' ').map_or(0, |i| i + 1));
                self.refilter();
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.refilter();
            }
            KeyCode::Char(c) if !key.modifiers.intersects(TYPING_BLOCKERS) => {
                self.query.push(c);
                self.refilter();
            }
            _ => {}
        }
        None
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<Option<String>> {
        loop {
            terminal.draw(|frame| self.draw(frame))?;
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if let Some(result) = self.handle_key(key) {
                return Ok(result);
            }
        }
    }
}

// Returns the chosen item as passed in (ANSI codes included), or None on abort.
pub fn select(items: &[String], title: &str) -> io::Result<Option<String>> {
    let mut terminal = ratatui::init();
    let result = Picker::new(items, title).run(&mut terminal);
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn indices(items: &[&str], query: &str) -> Vec<usize> {
        let mut matcher = Matcher::new(Config::DEFAULT);
        rank(&mut matcher, &plain(items), query)
            .iter()
            .map(|m| m.index)
            .collect()
    }

    #[test]
    fn empty_query_keeps_order() {
        assert_eq!(indices(&["b", "a"], ""), vec![0, 1]);
    }

    #[test]
    fn matches_fuzzy_and_case_insensitive() {
        let items = ["tmux-booster", "dotfiles", "Booster"];
        assert_eq!(indices(&items, "tbst"), vec![0]);
        assert_eq!(indices(&items, "boo").len(), 2);
    }

    #[test]
    fn smart_case_is_sensitive_with_uppercase() {
        assert_eq!(indices(&["booster", "Booster"], "Boo"), vec![1]);
    }

    #[test]
    fn ranks_word_starts_first() {
        assert_eq!(
            indices(&["settings/backup", "tmux-booster"], "tb"),
            vec![1, 0]
        );
    }

    #[test]
    fn requires_characters_in_order() {
        assert!(indices(&["abc"], "cba").is_empty());
    }

    #[test]
    fn highlights_matched_characters() {
        let text = highlight(Text::raw("abc"), &[1]);
        let styles: Vec<bool> = text.lines[0]
            .spans
            .iter()
            .map(|span| span.style.fg == Some(BLUE))
            .collect();
        assert_eq!(styles, vec![false, true, false]);
    }

    fn press(
        picker: &mut Picker,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<Option<String>> {
        picker.handle_key(KeyEvent::new(code, modifiers))
    }

    fn type_query(picker: &mut Picker, query: &str) {
        for c in query.chars() {
            press(picker, KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    #[test]
    fn enter_without_matches_keeps_picker_open() {
        let items = plain(&["alpha"]);
        let mut picker = Picker::new(&items, "t");
        type_query(&mut picker, "zzz");
        assert_eq!(press(&mut picker, KeyCode::Enter, KeyModifiers::NONE), None);
    }

    #[test]
    fn enter_returns_selected_item() {
        let items = plain(&["alpha", "beta"]);
        let mut picker = Picker::new(&items, "t");
        type_query(&mut picker, "bet");
        assert_eq!(
            press(&mut picker, KeyCode::Enter, KeyModifiers::NONE),
            Some(Some("beta".to_string()))
        );
    }

    #[test]
    fn alt_characters_are_not_typed() {
        let items = plain(&["alpha"]);
        let mut picker = Picker::new(&items, "t");
        press(&mut picker, KeyCode::Char('b'), KeyModifiers::ALT);
        assert_eq!(picker.query, "");
    }

    #[test]
    fn visible_tail_keeps_the_end_of_long_queries() {
        assert_eq!(visible_tail("abcdef", 3), "def");
        assert_eq!(visible_tail("abc", 10), "abc");
        assert_eq!(visible_tail("héllo", 4), "éllo");
    }

    #[test]
    fn highlight_merges_adjacent_characters_into_runs() {
        let text = highlight(Text::raw("abcd"), &[1, 2]);
        let spans: Vec<&str> = text.lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(spans, vec!["a", "bc", "d"]);
    }

    #[test]
    fn selection_stays_inside_the_scrolled_window() {
        let items: Vec<String> = (0..30).map(|n| format!("item{n}")).collect();
        let mut picker = Picker::new(&items, "t");
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 8)).unwrap();
        for _ in 0..12 {
            picker.move_selection(1);
            terminal.draw(|frame| picker.draw(frame)).unwrap();
            let height = picker.page;
            assert!((picker.offset..picker.offset + height).contains(&picker.selected));
        }
        assert!(picker.offset > 0);
    }

    #[test]
    fn escape_and_ctrl_c_abort() {
        let items = plain(&["alpha"]);
        let mut picker = Picker::new(&items, "t");
        assert_eq!(
            press(&mut picker, KeyCode::Esc, KeyModifiers::NONE),
            Some(None)
        );
        assert_eq!(
            press(&mut picker, KeyCode::Char('c'), KeyModifiers::CONTROL),
            Some(None)
        );
    }

    #[test]
    fn backspace_removes_the_last_character() {
        let items = plain(&["alpha"]);
        let mut picker = Picker::new(&items, "t");
        type_query(&mut picker, "alx");
        press(&mut picker, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(picker.query, "al");
    }

    #[test]
    fn ctrl_u_clears_and_ctrl_w_deletes_the_last_word() {
        let items = plain(&["alpha"]);
        let mut picker = Picker::new(&items, "t");
        type_query(&mut picker, "foo bar");
        press(&mut picker, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(picker.query, "foo ");
        press(&mut picker, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(picker.query, "");
        type_query(&mut picker, "foo bar");
        press(&mut picker, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(picker.query, "");
    }

    #[test]
    fn selection_moves_with_ctrl_keys_and_clamps_at_the_ends() {
        let items = plain(&["a1", "a2", "a3"]);
        let mut picker = Picker::new(&items, "t");
        press(&mut picker, KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert_eq!(picker.selected, 0);
        for _ in 0..5 {
            press(&mut picker, KeyCode::Char('j'), KeyModifiers::CONTROL);
        }
        assert_eq!(picker.selected, 2);
        press(&mut picker, KeyCode::Char('p'), KeyModifiers::CONTROL);
        assert_eq!(picker.selected, 1);
    }

    #[test]
    fn selected_item_follows_the_filtered_ranking() {
        let items = plain(&["settings/backup", "tmux-booster"]);
        let mut picker = Picker::new(&items, "t");
        type_query(&mut picker, "tb");
        assert_eq!(picker.selected_item().as_deref(), Some("tmux-booster"));
        press(&mut picker, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(picker.selected_item().as_deref(), Some("settings/backup"));
    }

    #[test]
    fn editing_the_query_resets_the_selection() {
        let items = plain(&["a1", "a2", "a3"]);
        let mut picker = Picker::new(&items, "t");
        press(&mut picker, KeyCode::Down, KeyModifiers::NONE);
        type_query(&mut picker, "a");
        assert_eq!(picker.selected, 0);
    }
}
