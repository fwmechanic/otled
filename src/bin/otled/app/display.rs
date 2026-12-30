//! Screen layout for the editor, overlays, prompts and status line.

use super::*;

/// Keep the end of a path without splitting a wide or accented character.
fn path_suffix(path: &str, room: usize) -> &str {
    let span = Span::raw(path);
    let mut excess = span.width().saturating_sub(room);
    let mut start = 0;
    for glyph in span.styled_graphemes(Style::new()) {
        if excess == 0 {
            break;
        }
        start += glyph.symbol.len();
        excess = excess.saturating_sub(Span::raw(glyph.symbol).width());
    }
    &path[start..]
}

/// Break a path at terminal cell boundaries. A wide glyph can leave
/// an unused cell at the end of a row, so total width alone cannot
/// decide whether a confirmation fits.
fn wrapped(text: &str, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for glyph in Span::raw(text).styled_graphemes(Style::new()) {
        let cells = Span::raw(glyph.symbol).width();
        if used + cells > width {
            lines.push(Line::from(std::mem::take(&mut row)));
            used = 0;
        }
        row.push_str(glyph.symbol);
        used += cells;
    }
    lines.push(Line::from(row));
    lines
}

/// Strip colors before Ratatui compares frames. Otherwise Crossterm emits an
/// empty color sequence that resets attributes such as DIM.
pub(super) fn strip_colors(frame: &mut Frame) {
    for cell in &mut frame.buffer_mut().content {
        cell.fg = Color::Reset;
        cell.bg = Color::Reset;
        cell.underline_color = Color::Reset;
    }
}

/// Draw the rows of a list in the outline's place, keeping the chosen row's
/// bar from the first text cell to the edge of the window.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_list(
    lines: &mut Vec<Line<'static>>,
    look: Look,
    width: usize,
    room: usize,
    chosen: usize,
    count: usize,
    typing: bool,
    chosen_row: &mut Option<usize>,
    row: &dyn Fn(usize) -> (String, Style),
) {
    let first = (chosen + 1).saturating_sub(room);
    if !typing {
        *chosen_row = Some(1 + chosen - first);
    }
    for n in first..count.min(first + room) {
        let (text, plain) = row(n);
        let cells: Vec<_> = text.chars().take(width).collect();
        let end = if n == chosen { width } else { cells.len() };
        lines.push(line_of((0..end).map(|col| {
            let style = if n == chosen && col >= 1 {
                look.bar.patch(plain)
            } else {
                plain
            };
            (cells.get(col).copied().unwrap_or(' '), style)
        })));
    }
}

/// The status line above a startup outline picker.
pub(super) fn picker_status_line(
    look: Look,
    width: usize,
    text: &str,
    refused: bool,
) -> Line<'static> {
    let plain = Style::new();
    let style = if refused { look.refusal } else { plain };
    let mut line = line_of([('═', look.rule), (' ', plain)]);
    line.push_span(Span::styled(text.to_string(), style));
    line.push_span(" ");
    let used = line.width();
    if used < width {
        line.push_span(Span::styled("═".repeat(width - used), look.rule));
    }
    line
}

impl App {
    pub(super) fn draw_terminal(&mut self, frame: &mut Frame, no_color: bool) {
        self.draw(frame);
        if no_color {
            strip_colors(frame);
        }
    }

    fn overwrite_rows(&self, width: usize) -> Option<Vec<Line<'static>>> {
        let detail = match self.asking.as_ref()? {
            Asking::Export { file, .. } => format!("Exists: {}", self.destination(file)),
            Asking::Overwrite(_) => format!("Changed: {}", self.destination(&self.file)),
            _ => return None,
        };
        Some(wrapped(&detail, width))
    }

    // Input and rendering use the very same rows. Leave one for Y/N.
    pub(super) fn overwrite_clipped(&self, width: u16, height: u16) -> bool {
        self.overwrite_rows(width.into())
            .is_some_and(|lines| lines.len() >= usize::from(height))
    }

    /// SKPlus's arrangement without its frame and key legend: one line at the top
    /// with all that otled has to say, and the outline below it. While a note's
    /// window is open the note is there in the outline's place.
    pub(super) fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let (width, height) = (usize::from(area.width), usize::from(area.height));
        if !usable(area.width, area.height) {
            frame.render_widget(Paragraph::new("Resize to 20x3"), area);
            return;
        }
        if let Some(asking) = &self.asking {
            if Line::from(self.question(asking)).width()
                + if self.file.read_only_reason().is_some() {
                    17
                } else {
                    9
                }
                > width
                && self.help.is_none()
            {
                let (action, detail) = match asking {
                    Asking::Export { .. } | Asking::Overwrite(_) => {
                        let mut lines = self.overwrite_rows(width).expect("an overwrite");
                        if lines.len() >= height {
                            frame.render_widget(
                                Paragraph::new("Resize to overwrite\nN or Esc to cancel"),
                                area,
                            );
                        } else {
                            lines.insert(0, Line::styled("Overwrite? Y/N", self.look.title));
                            frame.render_widget(Paragraph::new(lines), area);
                        }
                        return;
                    }
                    Asking::Displaced(path) => {
                        // Keep the identifying timestamp or temporary filename
                        // intact. Account for wide characters in local paths.
                        let mut lines = vec![Line::styled("Saved both. Esc back", self.look.title)];
                        lines.extend(wrapped(path, width));
                        if lines.len() > height {
                            lines.truncate(1);
                            lines.push(Line::from("Other edit kept."));
                            lines.push(Line::from("Resize to see path"));
                        }
                        frame.render_widget(Paragraph::new(lines), area);
                        return;
                    }
                    Asking::Abandon => ("Abandon edits? Y/N", String::new()),
                    Asking::Truncate { room, .. } => {
                        ("T truncate Esc stop", format!("Paste too long\n{room} fit"))
                    }
                    Asking::MakeHeadline(word) => ("Make headline? Y/N", word.clone()),
                    Asking::Tell { prompt, .. } => ("Tell", prompt.clone()),
                };
                let mut lines = vec![Line::styled(action, self.look.title)];
                for part in detail.lines() {
                    let chars: Vec<_> = part.chars().collect();
                    let room = (height - lines.len()) * width;
                    if room == 0 {
                        break;
                    }
                    let clipped = if chars.len() > room {
                        format!(
                            "…{}",
                            chars[chars.len() + 1 - room..].iter().collect::<String>()
                        )
                    } else {
                        part.to_owned()
                    };
                    let cells: Vec<_> = clipped.chars().collect();
                    lines.extend(
                        cells
                            .chunks(width)
                            .map(|row| Line::from(row.iter().collect::<String>())),
                    );
                }
                frame.render_widget(Paragraph::new(lines), area);
                return;
            }
        }
        if let Some(review) = &self.query_review {
            let lines = review.lines(width, height, self.look.title, self.look.query);
            frame.render_widget(Paragraph::new(lines), area);
            return;
        }
        self.ed.set_size(height - 1, width);

        let look = self.look;
        // A tag shows what it is worth at this moment.
        self.ed.set_clock(Clock::of((self.now)()));
        // The list of keys takes the place of the outline, or of the note.
        let mut key_list = Vec::new();
        if let Some(page) = self.help {
            let mut pages = key_list_pages(self.ed.key_list(), width, height - 1, look.title);
            self.help_pages = pages.len().max(1);
            let page = page.min(self.help_pages - 1);
            self.help = Some(page);
            if page < pages.len() {
                key_list = pages.swap_remove(page);
            }
        }
        let overlay = self.overlay();
        let listed = overlay.is_some();
        let spans = if listed {
            Default::default()
        } else {
            self.ed.note_spans()
        };
        let (status, question_end) = self.status_line(width, spans.has_links, listed);
        let mut lines = vec![status];
        lines.extend(key_list.into_iter().map(line_of));
        let mut chosen_row = None;
        let room = height - 1;
        let mut list =
            |chosen: usize, count: usize, typing: bool, row: &dyn Fn(usize) -> (String, Style)| {
                draw_list(
                    &mut lines,
                    look,
                    width,
                    room,
                    chosen,
                    count,
                    typing,
                    &mut chosen_row,
                    row,
                );
            };
        match overlay {
            Some(Overlay::Choices(chosen)) => {
                let items = &self.choices.as_ref().unwrap().0;
                list(chosen, items.len(), false, &|n| {
                    let text = items[n].text();
                    let row = if matches!(items[n], Listed::Root { .. }) {
                        format!(
                            " {:>width$}  {text}",
                            n + 1,
                            width = items.len().ilog10() as usize + 1
                        )
                    } else {
                        format!("  {text}")
                    };
                    (row, Style::new())
                });
            }
            Some(Overlay::Filters(chosen)) => list(chosen, Filter::ALL.len(), false, &|n| {
                let filter = Filter::ALL[n];
                (
                    format!(
                        "  {}  {}",
                        filter.letter().to_ascii_uppercase(),
                        filter.name()
                    ),
                    Style::new(),
                )
            }),
            Some(Overlay::Options(chosen)) => list(chosen, search::ROWS.len(), false, &|n| {
                let value = self.ed.search_options().shown(n);
                let label = (width - 5).min(22);
                let name = if n == 3 && label <= 16 {
                    "Whole Words"
                } else {
                    search::ROWS[n]
                };
                (format!("  {name:label$}{value}"), Style::new())
            }),
            Some(Overlay::Lost(chosen)) => {
                self.lost_page = room;
                let lost = self.lost.as_ref().unwrap();
                list(chosen, lost.rows.len(), lost.typing.is_some(), &|n| {
                    let style = if lost.again[n] {
                        look.pale
                    } else {
                        Style::new()
                    };
                    (lost.widths.row(&lost.rows[n], width), style)
                });
            }
            _ => {}
        }
        let note = self.ed.note().filter(|_| !listed);
        if let Some(note) = note {
            // A URL in the note is set off, and so is the text that a Search
            // Replace asks about.
            let otl::note::NoteSpans {
                links,
                wiki,
                unmade,
                ..
            } = spans;
            let asked = self.ed.note_asked();
            let selected = self.ed.note_selection();
            let rows = note.window().into_iter().zip(links).enumerate();
            for (at, (row, links)) in rows {
                let asked = asked.as_ref().filter(|asked| asked.0 == at);
                let selection = selected
                    .iter()
                    .find(|(row, _)| *row == at)
                    .map(|(_, cols)| cols);
                let within = |words: &[Vec<std::ops::Range<usize>>], col: usize| {
                    let words = words.get(at).map_or(&[][..], |cols| &cols[..]);
                    words.iter().any(|word| word.contains(&col))
                };
                let cells: Vec<char> = row.chars().collect();
                let end = asked
                    .map_or(0, |asked| asked.1.end)
                    .max(cells.len())
                    .max(selection.map_or(0, |range| range.end));
                lines.push(line_of((0..end.min(width)).map(|col| {
                    let link = links.iter().any(|link| link.contains(&col));
                    let style = match asked.is_some_and(|asked| asked.1.contains(&col))
                        || selection.is_some_and(|range| range.contains(&col))
                    {
                        true => look.asked_in_note,
                        false if link => look.link,
                        false if within(&wiki, col) => look.wiki,
                        false if within(&unmade, col) => look.unmade,
                        false => Style::new(),
                    };
                    (cells.get(col).copied().unwrap_or(' '), style)
                })));
            }
        }
        let outline = if note.is_some() || listed {
            Vec::new()
        } else {
            self.ed.window()
        };
        for row in outline {
            // The bar, and the band of the marked block, run from where the
            // text starts to the window's edge: the marks before the text
            // are not on them.
            let band = match (row.current, row.in_block) {
                (true, true) => Some(look.bar_in_block),
                (true, false) => Some(look.bar),
                (false, true) => Some(look.block),
                (false, false) => None,
            };
            let cells: Vec<char> = row.text.chars().collect();
            let end = if band.is_some() { width } else { cells.len() };
            lines.push(line_of((0..end).map(|col| {
                let band = band.filter(|_| col >= row.text_from);
                let mark = row.marks.contains(&col);
                let asked = row.asked.as_ref().is_some_and(|asked| asked.contains(&col));
                let style = match (band, mark) {
                    _ if asked => look.asked,
                    (Some(band), _) => band,
                    (None, true) => look.mark,
                    (None, false) => Style::new(),
                };
                // A WikiWord that a headline begins with is a link, in the
                // WikiWords' color; one that none begins with has a line of
                // that color.
                let within =
                    |words: &[std::ops::Range<usize>]| words.iter().any(|word| word.contains(&col));
                let style = match (within(&row.links), within(&row.unmade)) {
                    (true, _) => style.patch(look.wiki),
                    (false, true) => style.patch(look.unmade),
                    (false, false) => style,
                };
                // A time tag has its own color, but not on a bar that is
                // reverse video. In a filter's view it is green if it holds
                // under the filter and red if it does not, on any bar.
                let tagged = row.tags.iter().find(|(cols, _)| cols.contains(&col));
                let style = match tagged.map(|(_, show)| show) {
                    Some(_) if asked => style,
                    Some(tag::Show::Known) if band.is_none() || look.tag_on_band => {
                        style.patch(look.tag)
                    }
                    Some(tag::Show::Holds) => style.patch(look.holds),
                    Some(tag::Show::Fails) => style.patch(look.fails),
                    _ => style,
                };
                // The headline that the WikiWord at the cursor leads to has
                // its first word, which is that word, in reverse video.
                let target = row.target.as_ref().is_some_and(|word| word.contains(&col));
                let style = match target && !asked {
                    true => style.patch(look.target),
                    false => style,
                };
                let selected = row
                    .selected
                    .as_ref()
                    .is_some_and(|range| range.contains(&col));
                // A URL in a headline is underlined as in a note, on a bar
                // and over a tag or WikiWord. Search Replace and a selection
                // keep their own style.
                let style = match within(&row.urls) && !asked && !selected {
                    true => style.patch(look.link),
                    false => style,
                };
                let style = if selected { look.asked } else { style };
                // Leave marks, bands, links, tags and highlights alone,
                // including on terminals that implement dim as an attribute.
                let style = if row.dimmed
                    && tagged.is_none()
                    && col >= row.text_from
                    && style == Style::new()
                {
                    look.pale
                } else {
                    style
                };
                match cells.get(col).copied().unwrap_or(' ') {
                    MARK_CLOSED if mark && row.dim_triangle => (CLOSED_AS_DRAWN, look.pale),
                    MARK_CLOSED if mark => (CLOSED_AS_DRAWN, style),
                    MARK_NOTE if mark && row.link => (LINK_AS_DRAWN, style),
                    // SKPlus's mark of the cursor's headline is not drawn:
                    // the bar says which headline that is.
                    _ if row.cursor_mark == Some(col) => (' ', style),
                    cell => (cell, style),
                }
            })));
        }
        frame.render_widget(Paragraph::new(lines), area);

        let at = match (question_end, self.ed.note()) {
            _ if chosen_row.is_some() => (2, chosen_row.unwrap_or(1)),
            (Some(col), _) => (col, 0),
            (None, Some(note)) => (note.cursor_col(), 1 + note.cursor_row()),
            (None, None) => (self.ed.cursor_col(), 1 + self.ed.cursor_row()),
        };
        frame.set_cursor_position(Position::new(at.0.min(width - 1) as u16, at.1 as u16));
    }

    /// The status line, and where the cursor goes on it while a question or a
    /// "Cannot" message is up. From the left: the file's name (`shown_name`);
    /// a dot once the outline has changed, set off as nothing else on the line
    /// is; what otled says or asks; then a rule to the window's edge. SKPlus
    /// has these on its frame's two lines and in a box over the window, with
    /// the cursor's line and level, which otled does not show. While a note's
    /// window is open, the name gives its place to the note's mark and the
    /// text of the note's headline.
    fn status_line(
        &self,
        width: usize,
        has_links: bool,
        listed: bool,
    ) -> (Line<'static>, Option<usize>) {
        // A recovery path can use wide characters. Its full question fits
        // here in terminal cells, without the file or headline prefix.
        if let Some(asking @ Asking::Displaced(_)) = &self.asking {
            let text = self.question(asking);
            let cells = Line::from(text.as_str()).width();
            return (Line::styled(text, self.look.title), Some(cells));
        }
        // The question itself includes the resolved destination, even
        // from an open note or while switching outlines.
        let listed = listed
            || matches!(
                self.asking,
                Some(Asking::Overwrite(_) | Asking::Export { .. })
            );
        let len = |s: &str| Span::raw(s).width();
        let look = self.look;
        // A list in the outline's place (the keys, the Search Options, a
        // note's URLs, what the saves took away) has the line for what it is
        // and for its keys: the file's name or the note's headline says
        // nothing about a list, and is left out. The dot stays.
        let (mut state, state_style) = if self.file.read_only_reason().is_some() {
            ("Read-only", look.read_only)
        } else if self.ed.changed() {
            (CHANGED, look.changed)
        } else {
            ("", Style::new())
        };
        // A question and a "Cannot" message have the cursor, as SKPlus's box has,
        // until a key answers.
        let notice = self.ed.notice();
        // A box that asks for a text is on the status line too: SKPlus's words
        // for it and the text around the cursor. A refusal takes the box's
        // place until the next key.
        let prompt = self.ed.prompt().filter(|_| self.help.is_none());
        let field = match prompt {
            Some(Prompt::Replace {
                text: field,
                with: None,
            }) => Some(("Search for:", field)),
            Some(Prompt::Replace {
                with: Some(field), ..
            }) => Some(("Replace with:", field)),
            Some(Prompt::Write { what, name }) => Some((write_asks(*what), name)),
            Some(Prompt::Link { field, .. }) => Some(("Link target:", field)),
            Some(Prompt::Options { .. }) => None,
            None if self.help.is_none() => {
                let asks = match self.ed.argument_count() {
                    2 => "Arg x2:",
                    3.. => "Arg x3:",
                    _ => "Arg:",
                };
                self.ed.argument_field().map(|field| (asks, field))
            }
            None => None,
        };
        // A search in the recovery list uses the same field layout,
        // with its cursor always at the end of the term.
        let lost = self.lost.as_ref().filter(|_| self.help.is_none());
        let field = field
            .map(|(asks, f)| (asks, f.text.as_slice(), f.cursor, f.offered()))
            .or_else(|| {
                let text = lost?.typing.as_deref()?;
                Some(("Find:", text, text.len(), false))
            });
        let boxed = field.is_some();
        let mut after_cursor = 0;
        let field = field
            .filter(|_| self.message.is_empty() && self.asking.is_none())
            .map(|(asks, bytes, cursor, offered)| {
                // Before the box's words a rule and a space, and the dot with
                // its rule if it shows; behind the text a space, the cursor's
                // cell and a space.
                // Leave at least four cells of the field in a narrow window.
                if state == "Read-only" && width < len(state) + len(asks) + 13 {
                    state = "RO";
                }
                let before = match state.is_empty() {
                    true => 2,
                    false => len(state) + 5,
                };
                let asks = if width < before + len(asks) + 8 {
                    match prompt {
                        Some(Prompt::Write { .. }) => "File:",
                        Some(Prompt::Link { .. }) => "Link:",
                        Some(Prompt::Replace { with: None, .. }) => "Find:",
                        Some(Prompt::Replace { .. }) => "With:",
                        _ => asks,
                    }
                } else {
                    asks
                };
                let room = width.saturating_sub(before + len(asks) + 4);
                let from = cursor
                    .saturating_sub(room / 2)
                    .min(bytes.len().saturating_sub(room));
                let end = (from + room).min(bytes.len());
                after_cursor = end - cursor;
                let text: String = bytes[from..end].iter().map(|&b| screen_char(b)).collect();
                (asks, text, offered)
            });
        let options = matches!(prompt, Some(Prompt::Options { .. }));
        let asks = self.asking.is_some() || notice.is_some() || self.help.is_some() || boxed;
        let keys = self.help.map(|page| {
            let place = match self.ed.note() {
                Some(_) => "a note",
                None => "the outline",
            };
            match self.help_pages {
                1 => format!("Keys in {place}: any key goes back"),
                pages => format!(
                    "Keys, page {} of {pages}: pgdn or pgup; any other key goes back",
                    page + 1
                ),
            }
        });
        // A text given last time is offered: it is drawn as chosen, since the
        // first character typed takes its place.
        let typed = field.as_ref().is_some_and(|(_, text, _)| !text.is_empty());
        let offered = match &field {
            Some((asks, text, true)) if !text.is_empty() => Some(asks.len() + 1),
            _ => None,
        };
        let (said, refused) = match (keys, self.asking.as_ref(), notice, self.ed.prefix()) {
            (Some(keys), ..) => (keys, false),
            (None, None, None, _) if field.is_some() => {
                let (asks, text, _) = field.unwrap_or_default();
                match text.is_empty() {
                    true => (asks.to_string(), false),
                    false => (format!("{asks} {text}"), false),
                }
            }
            (None, None, None, _) if options && self.message.is_empty() => {
                (OPTIONS_KEYS.to_string(), false)
            }
            (None, Some(asking), _, _) => (self.question(asking), false),
            (None, None, Some(notice), _) => {
                let mut text = notice.said();
                if notice == Notice::Replace && width < len(text) + 9 {
                    return (Line::from(text), Some(len(text)));
                }
                if let Notice::DeleteHeadline { note, hidden } = notice {
                    // A destructive question must fit even at 20 columns.
                    // Give it the entire row if the rules and dot won't fit.
                    let extra = if state.is_empty() { 5 } else { 8 + len(state) };
                    if len(text) + extra > width {
                        text = match (note, hidden) {
                            (true, true) => "Del branch+note? Y/N",
                            (true, false) => "Del line+note? Y/N",
                            _ => "Del branch? Y/N",
                        };
                        if len(text) + extra > width {
                            return (Line::from(text), Some(len(text)));
                        }
                    }
                }
                (text.to_string(), !notice.is_question())
            }
            (None, None, None, Some(key)) => (key.to_string(), false),
            (None, None, None, None) if lost.is_some() && self.message.is_empty() => {
                let (at, of) = lost.map_or((0, 0), |list| (list.chosen + 1, list.rows.len()));
                (
                    format!("{}Taken away by a save, {at} of {of}: Arg, {} find, enter restores, esc closes", lost.unwrap().warning,self.find_keys(Form::TextArg)),
                    false,
                )
            }
            // Show the picker keys unless a command just reported a result.
            (None, None, None, None) if self.choices.is_some() && self.message.is_empty() => {
                let keys = match self.choices.as_ref().and_then(|(items, _)| items.first()) {
                    Some(Listed::Root { follow: true, .. }) => {
                        "Move and follow: Up/Down or number selects root  Enter moves  Esc cancels"
                    }
                    Some(Listed::Root { .. }) => {
                        "Move and stay: Up/Down or number selects root  Enter moves  Esc cancels"
                    }
                    Some(Listed::Headline(..)) => HEADLINE_LIST_KEYS,
                    Some(Listed::Outline(..)) => outline_picker_keys(self.outlines_by_name),
                    _ => URL_LIST_KEYS,
                };
                (keys.to_string(), false)
            }
            (None, None, None, None) if self.filters.is_some() && self.message.is_empty() => {
                (FILTER_KEYS.to_string(), false)
            }
            (None, None, None, None) if self.ed.argument_active() && self.message.is_empty() => {
                let text = match self.ed.argument_count() {
                    2 if self.ed.argument_form() == Form::StreamArg => {
                        "Arg x2: select a single line to find".to_owned()
                    }
                    2 => format!(
                        "Arg x2: {} use regex",
                        self.find_keys(self.ed.argument_form())
                    ),
                    3.. => format!(
                        "Arg x3: {} saves the outline",
                        self.binding(EditorCommand::Save, Form::NullArg3)
                    ),
                    _ => "Arg: type or move to select".to_owned(),
                };
                (text, false)
            }
            // With nothing else to say, what the time tag at the cursor is
            // worth, or a compact reading of the link it is on.
            (None, None, None, None) if self.message.is_empty() && !listed => {
                match &self.autosave.warning {
                    Some(warning) => (warning.chars().take(width).collect(), true),
                    None => {
                        let detail = self.ed.tag_at_cursor().or_else(|| {
                            let url = self.ed.url_at_cursor()?;
                            let compact = url::compact(&url);
                            (compact != url).then_some(compact)
                        });
                        (
                            detail.unwrap_or_default().chars().take(width).collect(),
                            false,
                        )
                    }
                }
            }
            (None, None, None, None) => {
                // A pasted search term can be much longer than the screen.
                // Keep it for a resize, but only style what could be visible.
                let shown: String = self.message.chars().take(width).collect();
                if state == "Read-only" && len(state) + 5 + len(&shown) > width {
                    state = "RO";
                }
                (shown, self.refused)
            }
        };
        let mut parts: Vec<(Part, String)> = [(Part::State, state.to_owned()), (Part::Said, said)]
            .into_iter()
            .filter(|(_, part)| !part.is_empty())
            .collect();
        // "═ part ═ part " and, for a question, the cursor's cell and a space.
        let taken = |parts: &[(Part, String)]| {
            let between = 3 * parts.len().saturating_sub(1);
            let text: usize = parts.iter().map(|(_, p)| len(p)).sum();
            3 + text + between + if asks { 2 } else { 0 }
        };
        // In a narrow window the name gives way: of a path its end is kept, as
        // long as the file's own name shows whole. What is left is cut at the
        // window's edge. Of a note's headline the start is kept, as much as
        // there is room for. (The one more is the rule that ends the line.)
        let others = taken(&parts) + if parts.is_empty() { 0 } else { 3 };
        let room = width.saturating_sub(others + 1);
        let noted = self.ed.note().is_some() && !listed;
        let headline = self.ed.current().filter(|_| noted);
        if let Some(headline) = headline {
            let text = headline.text.iter().map(|&b| screen_char(b));
            // The headline's mark is the one it has in the outline.
            let mark = match !has_links {
                true => MARK_NOTE,
                false => LINK_AS_DRAWN,
            };
            let shown: String = [mark, ' '].into_iter().chain(text).take(room).collect();
            if len(&shown) > 2 || headline.text.is_empty() && room >= 1 {
                parts.insert(0, (Part::Headline, shown.trim_end().to_string()));
            }
        }
        let name = shown_name(&self.name, &self.display_home);
        let file = len(name.rsplit('/').next().unwrap_or_default());
        // A hoisted headline is named after the file, its start at least, if
        // the window has room for both; the hoisted block, and a filter's
        // view, by the number of its parts, and by the headline that the
        // cursor's part is under in the outline, if there is room for that
        // too.
        let hoisted = self.ed.hoisted().filter(|_| headline.is_none() && !listed);
        let start = |h: &Headline| -> String {
            let text = h.text.iter().map(|&b| screen_char(b));
            text.take(HOIST_CHARS).collect()
        };
        let hoisted: Vec<String> = match hoisted {
            Some(Hoisted::Headline(h)) => vec![start(h)],
            Some(Hoisted::Parts(parts)) => {
                let what = self.ed.hoisted_by().map_or("the block", Filter::name);
                let parts = match parts {
                    1 => format!("{what}: 1 part"),
                    parts => format!("{what}: {parts} parts"),
                };
                let under = self.ed.part_under().map(start);
                let under = under.map(|under| format!("{parts}, under {}", under.trim_end()));
                under.into_iter().chain([parts]).collect()
            }
            None => Vec::new(),
        };
        let hoisted = hoisted.into_iter().map(|text| {
            let shown: String = [MARK_HOIST, ' '].into_iter().chain(text.chars()).collect();
            shown.trim_end().to_string()
        });
        let mut room = room;
        let mut hoisted = hoisted.filter(|shown| room >= file + 3 + len(shown));
        if let Some(hoisted) = hoisted.next() {
            room -= 3 + len(&hoisted);
            parts.insert(0, (Part::Hoist, hoisted));
        }
        if headline.is_none() && room >= file && !listed {
            parts.insert(0, (Part::Name, path_suffix(&name, room).to_owned()));
        }

        // The line as cells, each with its style: only the rules between the
        // parts are rules, whatever a name or a headline holds.
        let plain = Style::new();
        let mut line: Vec<(char, Style)> = vec![('═', look.rule)];
        let put = |line: &mut Vec<(char, Style)>, text: &str, style: Style| {
            line.extend(text.chars().map(|c| (c, style)));
        };
        if parts.is_empty() {
            put(&mut line, "  ", plain);
        }
        for (i, (part, text)) in parts.iter().enumerate() {
            if i > 0 {
                put(&mut line, "═", look.rule);
            }
            put(&mut line, " ", plain);
            // The first character of a note's headline is a mark.
            let first = text.chars().next().map_or(0, char::len_utf8);
            let (mark, rest) = match part {
                Part::Headline | Part::Hoist => (look.mark, plain),
                Part::State => (state_style, state_style),
                Part::Said if refused => (look.refusal, look.refusal),
                Part::Name | Part::Said => (plain, plain),
            };
            match offered.filter(|_| *part == Part::Said) {
                Some(from) => {
                    put(&mut line, &text[..from], plain);
                    put(&mut line, &text[from..], look.bar);
                }
                None => {
                    put(&mut line, &text[..first], mark);
                    put(&mut line, &text[first..], rest);
                }
            }
            put(&mut line, " ", plain);
        }
        // The cursor: a space behind a question, right behind a text.
        let mut line = line_of(line);
        let used = line.width();
        let question_end = asks.then_some(used.saturating_sub(usize::from(typed) + after_cursor));
        if asks {
            line.push_span("  ");
        }
        let fill = width.saturating_sub(used + if asks { 2 } else { 0 });
        line.push_span(Span::styled("═".repeat(fill), look.rule));
        (line, question_end)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use std::fs;
    #[test]
    fn compact_overwrites_show_the_resolved_file_or_accept_only_cancellation() {
        let (mut app, scratch) = app("long-overwrite-destination");
        keys(&mut app, "f9 x");
        let mut different = OUTLINE.to_vec();
        different.push(0);
        fs::write(&scratch.path, &different).unwrap();
        keys(&mut app, "c-4");
        let target = app.file.display_name();
        assert!(matches!(app.asking, Some(Asking::Overwrite(_))));
        for width in [20, 21, 40, 160] {
            let screen = draw(&mut app, width, 8);
            assert!(screen.rows.join("").contains(&target), "{:?}", screen.rows);
            assert!(app.accepts(Key::parse("y"), width, 8));
        }
        assert!(!app.accepts(Key::parse("y"), 20, 3));
        assert!(!app.accepts(None, 20, 3));
        assert!(app.accepts(Key::parse("n"), 20, 3));
        assert!(app.accepts(Key::parse("esc"), 20, 3));
        keys(&mut app, "n esc c-k w a enter");
        let alias = scratch.dir.join("a.otl");
        let actual = scratch.dir.join("資料 moved.otl");
        fs::rename(&alias, &actual).unwrap();
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        keys(&mut app, "c-k w a enter");
        assert!(matches!(app.asking, Some(Asking::Export { .. })));
        assert!(!app.accepts(Key::parse("y"), 20, 3));
        assert!(draw(&mut app, 160, 4).rows[0].contains("資料 moved.otl"));
        assert_eq!(fs::read(&scratch.path).unwrap(), different);
    }

    #[test]
    fn wrapping_leaves_room_for_a_wide_glyph_and_keeps_its_accents() {
        let text = format!("{}資{}e\u{301}", "a".repeat(19), "b".repeat(18));
        assert_eq!(Span::raw(&text).width(), 40);
        let lines = wrapped(&text, 20);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2].to_string(), "e\u{301}");
        assert!(lines.iter().all(|row| row.width() <= 20));
    }

    #[test]
    fn a_wide_directory_keeps_the_argument_cursor_after_the_text() {
        let (mut app, _scratch) = app("wide-path");
        app.name = "/資料/T.otl".into();
        keys(&mut app, "f10 x");
        for width in 20..30 {
            let (buffer, cursor) = cells(&mut app, width, 4);
            assert_eq!(cursor.1, 0);
            assert_eq!(buffer[(cursor.0 - 1, 0)].symbol(), "x");
            assert_eq!(buffer[(width - 1, 0)].symbol(), "═");
        }
    }
    #[test]
    fn small_windows_show_questions_values_and_the_field_cursor() {
        let (mut app, scratch) = app("resize");
        keys(&mut app, "x c-q a");
        app.paste("abcdefghijklmnopqrstuvwxyz");
        let screen = draw(&mut app, 20, 3);
        assert!(screen.rows[0].contains("xyz"), "{:?}", screen.rows);
        assert!(screen.cursor.0 < 20);
        keys(&mut app, "home");
        assert!(draw(&mut app, 20, 3).rows[0].contains("abc"));
        keys(&mut app, "right");
        app.paste(&"Q".repeat(260));
        keys(&mut app, "t end");
        assert!(draw(&mut app, 20, 3).rows[0].contains("xyz"));
        assert!(
            matches!(app.ed.prompt(),Some(Prompt::Replace{text,..}) if text.text.starts_with(b"aQ") && text.text.len()==254)
        );
        keys(&mut app, "esc c-q o");
        assert!(draw(&mut app, 20, 3).rows[1].contains("YES"));
        keys(&mut app, "down down down");
        assert!(draw(&mut app, 20, 3).rows[2].contains("NO"));
        keys(&mut app, "esc");
        fs::write(&scratch.path, Editor::new().to_otl().unwrap()).unwrap();
        keys(&mut app, "c-4");
        let small = draw(&mut app, 20, 3);
        if app.overwrite_clipped(20, 3) {
            assert!(small.rows[0].contains("Resize to overwrite"));
        } else {
            assert!(small.rows[0].contains("Overwrite? Y/N"));
            assert!(small.rows[1..].join("").contains("T.otl"));
        }
        assert!(draw(&mut app, 14, 2).rows[0].contains("Resize"));
        assert!(draw(&mut app, 180, 3).rows[0].contains("T.otl changed on disk. Overwrite it?"));
        assert!(!usable(14, 2) && !usable(19, 3) && !usable(20, 2) && usable(20, 3));
        keys(&mut app, "n c-k w");
        let name = format!("{}tail.otl", "a".repeat(85));
        fs::write(scratch.dir.join(&name), OUTLINE).unwrap();
        app.paste(&name);
        keys(&mut app, "enter");
        assert!(app.overwrite_clipped(20, 3));
        assert!(draw(&mut app, 20, 3).rows[0].contains("Resize to overwrite"));
        for width in [60, 80] {
            let screen = draw(&mut app, width, 6);
            assert!(screen.rows[0].contains("Overwrite? Y/N"));
            assert!(screen.rows.join("").contains("tail.otl"));
        }
        keys(&mut app, "esc");
        assert!(
            matches!(app.ed.prompt(),Some(Prompt::Write{name:f,..}) if f.text==name.as_bytes())
        );
    }
    #[test]
    fn a_narrow_window_can_show_a_replace_prompt_with_an_offered_text() {
        let (mut app, _scratch) = app("narrow-offer");
        keys(&mut app, "x c-pgup c-q a x enter enter q c-q a");
        assert!(matches!(app.ed.prompt(), Some(Prompt::Replace { text, .. }) if text.offered()));
        for width in 20..45 {
            draw(&mut app, width, 6);
        }
        assert!(draw(&mut app, 60, 6).rows[0].contains("Search for: x"));
    }
}
