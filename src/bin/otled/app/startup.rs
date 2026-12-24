//! The picker that chooses an outline when `otled` starts on a directory.

use super::display::{draw_list, picker_status_line, strip_colors};
use super::*;
use std::collections::VecDeque;

pub(super) enum StartupAction {
    Exit,
    Open(PathBuf),
}

enum PickerNext {
    Continue,
    Exit,
    Open(Box<App>),
}

pub(super) struct PickerView {
    pub(super) no_color: bool,
    pub(super) look: Look,
}

pub(super) struct StartupPicker {
    items: Vec<Listed>,
    chosen: usize,
    by_name: bool,
    message: String,
    refused: bool,
}

impl StartupPicker {
    pub(super) fn new(paths: Vec<(PathBuf, Option<SystemTime>)>) -> Self {
        let (items, by_name) = outline_choices(paths, false);
        Self {
            items,
            chosen: 0,
            by_name,
            message: String::new(),
            refused: false,
        }
    }

    pub(super) fn refuse(&mut self, what: impl Into<String>) {
        self.message = what.into();
        self.refused = true;
    }

    fn key(&mut self, key: Key) -> Option<StartupAction> {
        self.message.clear();
        self.refused = false;
        if outline_picker_move(&key, &mut self.items, &mut self.chosen, &mut self.by_name) {
            return None;
        }
        match key.base {
            Base::Enter => match &self.items[self.chosen] {
                Listed::Outline(path, ..) => Some(StartupAction::Open(path.clone())),
                _ => unreachable!(),
            },
            Base::Esc => Some(StartupAction::Exit),
            _ => None,
        }
    }

    /// Handle one event. Focus reports always reach autosave, even while the
    /// window is too small for input, as in `App::run`. Enter logs the actual
    /// result of opening the chosen outline: its success, or the full error.
    fn handle_event(
        &mut self,
        event: &Event,
        usable: bool,
        keylog: Option<&mut std::fs::File>,
        autosave: &mut Autosave,
        now: Instant,
        open: &mut impl FnMut(&Path) -> Result<App, String>,
    ) -> PickerNext {
        autosave.observe(event, now);
        if !usable {
            return PickerNext::Continue;
        }
        let key = match event {
            Event::Key(ev) => term::key_of(ev),
            _ => None,
        };
        let action = key.and_then(|key| self.key(key));
        let (next, said) = match action {
            Some(StartupAction::Open(path)) => match open(&path) {
                Ok(mut app) => {
                    // Focus belongs to the terminal. The outline starts with no pending save.
                    app.autosave = std::mem::take(autosave);
                    app.autosave.reset_file();
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .replace(char::is_control, "?");
                    (PickerNext::Open(Box::new(app)), format!("Opened {name}"))
                }
                Err(why) => {
                    self.refuse(why.clone());
                    (PickerNext::Continue, why)
                }
            },
            Some(StartupAction::Exit) => (PickerNext::Exit, self.message.clone()),
            None => (PickerNext::Continue, self.message.clone()),
        };
        if let Some(log) = keylog {
            let line = log_line(event, key, None, &said, SystemTime::now());
            let _ = writeln!(log, "{line}");
        }
        next
    }

    pub(super) fn run(
        &mut self,
        terminal: &mut Terminal<impl Backend<Error = io::Error>>,
        early: &mut VecDeque<Event>,
        view: PickerView,
        mut keylog: Option<&mut std::fs::File>,
        mut open: impl FnMut(&Path) -> Result<App, String>,
    ) -> Result<Option<App>, String> {
        let mut autosave = Autosave::default();
        loop {
            let drawn = terminal
                .draw(|frame| self.draw(frame, view.no_color, view.look))
                .map_err(|e| format!("the terminal failed: {e}"))?
                .area;
            let event = match early.pop_front() {
                Some(event) => event,
                None => loop {
                    let wait = Duration::from_millis(if usable(drawn.width, drawn.height) {
                        500
                    } else {
                        50
                    });
                    if event::poll(wait).map_err(|e| format!("the terminal failed: {e}"))? {
                        break event::read().map_err(|e| format!("the terminal failed: {e}"))?;
                    }
                    let size = terminal
                        .size()
                        .map_err(|e| format!("the terminal failed: {e}"))?;
                    if (size.width, size.height) != (drawn.width, drawn.height) {
                        break Event::Resize(size.width, size.height);
                    }
                },
            };
            let size = terminal
                .size()
                .map_err(|e| format!("the terminal failed: {e}"))?;
            let usable_now = usable(drawn.width, drawn.height) && usable(size.width, size.height);
            match self.handle_event(
                &event,
                usable_now,
                keylog.as_deref_mut(),
                &mut autosave,
                Instant::now(),
                &mut open,
            ) {
                PickerNext::Continue => {}
                PickerNext::Exit => return Ok(None),
                PickerNext::Open(app) => return Ok(Some(*app)),
            }
        }
    }

    fn draw(&self, frame: &mut Frame, no_color: bool, look: Look) {
        let area = frame.area();
        if !usable(area.width, area.height) {
            frame.render_widget(Paragraph::new("Resize to 20x3"), area);
            return;
        }
        let (width, height) = (usize::from(area.width), usize::from(area.height));
        let text = if self.message.is_empty() {
            outline_picker_keys(self.by_name).to_string()
        } else {
            self.message.clone()
        };
        let status = picker_status_line(look, width, &text, self.refused);
        let mut lines = vec![status];
        let mut chosen_row = None;
        let items = &self.items;
        draw_list(
            &mut lines,
            look,
            width,
            height - 1,
            self.chosen,
            items.len(),
            false,
            &mut chosen_row,
            &|n| (format!("  {}", items[n].text()), Style::new()),
        );
        frame.render_widget(Paragraph::new(lines), area);
        if no_color {
            strip_colors(frame);
        }
        let row = chosen_row.unwrap_or(1) as u16;
        frame.set_cursor_position(Position::new(2.min(width - 1) as u16, row));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{draw, keys, OUTLINE};
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;
    use std::fs;
    use std::time::{Duration, UNIX_EPOCH};

    fn pressed(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> (Temp, PathBuf) {
        let dir = std::env::temp_dir().join(format!("otled-startup-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        (Temp(dir.clone()), dir)
    }

    fn write_at(path: &Path, seconds: u64) {
        fs::write(path, OUTLINE).unwrap();
        fs::File::open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }

    fn screen(picker: &mut StartupPicker, width: u16, height: u16) -> (Vec<String>, (u16, u16)) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| picker.draw(frame, false, Look::new(None)))
            .unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        let buffer = terminal.backend().buffer().clone();
        let rows = (0..height)
            .map(|y| {
                let mut row = String::new();
                for x in 0..width {
                    row.push_str(buffer[(x, y)].symbol());
                }
                row.trim_end().to_string()
            })
            .collect();
        (rows, (cursor.x, cursor.y))
    }

    fn press(picker: &mut StartupPicker, keys: &str) -> Option<StartupAction> {
        let mut action = None;
        for name in keys.split_whitespace() {
            action = picker.key(Key::parse(name).unwrap());
        }
        action
    }

    #[test]
    fn picker_preserves_focus_for_autosave_even_while_the_window_is_too_small() {
        let (_temp, dir) = temp("focus");
        let path = dir.join("only.OTL");
        write_at(&path, 100);
        let mut picker = StartupPicker::new(crate::file::outlines_in(&dir).unwrap());
        let mut autosave = Autosave::default();
        let mut open = |path: &Path| open_selected(path, 2);
        let t = Instant::now();
        let next = picker.handle_event(&Event::FocusLost, false, None, &mut autosave, t, &mut open);
        assert!(matches!(next, PickerNext::Continue));
        let PickerNext::Open(mut app) = picker.handle_event(
            &pressed(KeyCode::Enter),
            true,
            None,
            &mut autosave,
            t + Duration::from_secs(1),
            &mut open,
        ) else {
            panic!("expected the chosen outline");
        };
        // Opening clears any timer from the picker but keeps the terminal away.
        assert_eq!(
            app.autosave
                .wait(t + Duration::from_secs(1), Duration::from_secs(60)),
            Duration::from_secs(60)
        );
        keys(&mut app, "x");
        assert!(app.ed.changed());
        let edit = t + Duration::from_secs(5);
        app.autosave.observe(&pressed(KeyCode::Char('x')), edit);
        assert!(!app.autosave_if_due(edit + Duration::from_secs(29)));
        assert_eq!(fs::read(&path).unwrap(), OUTLINE);
        assert!(app.autosave_if_due(edit + Duration::from_secs(30)));
        assert_eq!(fs::read(&path).unwrap(), app.ed.to_otl());
    }

    #[test]
    fn picker_focus_gain_cancels_the_timer_along_with_focus_loss() {
        let (_temp, dir) = temp("focus-gain");
        let path = dir.join("only.OTL");
        write_at(&path, 100);
        let mut picker = StartupPicker::new(crate::file::outlines_in(&dir).unwrap());
        let mut autosave = Autosave::default();
        let mut open = |path: &Path| open_selected(path, 2);
        let t = Instant::now();
        picker.handle_event(&Event::FocusLost, true, None, &mut autosave, t, &mut open);
        picker.handle_event(
            &pressed(KeyCode::Down),
            true,
            None,
            &mut autosave,
            t + Duration::from_secs(1),
            &mut open,
        );
        picker.handle_event(
            &Event::FocusGained,
            true,
            None,
            &mut autosave,
            t + Duration::from_secs(2),
            &mut open,
        );
        let PickerNext::Open(mut app) = picker.handle_event(
            &pressed(KeyCode::Enter),
            true,
            None,
            &mut autosave,
            t + Duration::from_secs(2),
            &mut open,
        ) else {
            panic!("expected the chosen outline");
        };
        keys(&mut app, "x");
        let edit = t + Duration::from_secs(3);
        app.autosave.observe(&pressed(KeyCode::Char('x')), edit);
        assert!(!app.autosave_if_due(edit + Duration::from_secs(60)));
        assert_eq!(fs::read(&path).unwrap(), OUTLINE);
    }

    #[test]
    fn enter_logs_the_full_open_error_once_and_esc_logs_the_cancel_once() {
        let (_temp, dir) = temp("keylog-error");
        let long = format!("{}.OTL", "x".repeat(120));
        fs::write(dir.join(&long), b"invalid").unwrap();
        let mut picker = StartupPicker::new(crate::file::outlines_in(&dir).unwrap());
        let log_path = dir.join("events.log");
        let mut log = fs::File::create(&log_path).unwrap();
        let mut autosave = Autosave::default();
        let mut open = |path: &Path| open_selected(path, 2);
        let t = Instant::now();
        let next = picker.handle_event(
            &pressed(KeyCode::Enter),
            true,
            Some(&mut log),
            &mut autosave,
            t,
            &mut open,
        );
        assert!(matches!(next, PickerNext::Continue));
        assert!(picker.refused && picker.message.starts_with(&format!("Cannot open {long}:")));
        let text = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 1, "{text}");
        assert!(lines[0].contains("=> enter"), "{:?}", lines[0]);
        assert!(
            lines[0].ends_with(&format!("says {:?}", picker.message)),
            "{:?}",
            lines[0]
        );
        let next = picker.handle_event(
            &pressed(KeyCode::Esc),
            true,
            Some(&mut log),
            &mut autosave,
            t,
            &mut open,
        );
        assert!(matches!(next, PickerNext::Exit));
        let text = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[1].contains("=> esc"), "{:?}", lines[1]);
        assert!(lines[1].ends_with(r#"says """#), "{:?}", lines[1]);
    }

    #[test]
    fn enter_logs_a_successful_selection_once_and_opens_it() {
        let (_temp, dir) = temp("keylog-open");
        let path = dir.join("good.OTL");
        write_at(&path, 100);
        let mut picker = StartupPicker::new(crate::file::outlines_in(&dir).unwrap());
        let log_path = dir.join("events.log");
        let mut log = fs::File::create(&log_path).unwrap();
        let mut autosave = Autosave::default();
        let mut open = |path: &Path| open_selected(path, 2);
        let next = picker.handle_event(
            &pressed(KeyCode::Enter),
            true,
            Some(&mut log),
            &mut autosave,
            Instant::now(),
            &mut open,
        );
        let PickerNext::Open(app) = next else {
            panic!("expected the chosen outline");
        };
        assert!(app.name.ends_with("good.OTL"), "{}", app.name);
        let text = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 1, "{text}");
        assert!(lines[0].contains("=> enter"), "{:?}", lines[0]);
        assert!(
            lines[0].ends_with(r#"says "Opened good.OTL""#),
            "{:?}",
            lines[0]
        );
    }

    #[test]
    fn startup_picker_shares_list_order_keys_and_cursor_with_ctrl_o() {
        let (_temp, dir) = temp("order");
        for (name, time) in [("Z.OTL", 300), ("middle.OtL", 200), ("alpha.otl", 100)] {
            write_at(&dir.join(name), time);
        }
        let mut picker = StartupPicker::new(crate::file::outlines_in(&dir).unwrap());
        let (rows, cursor) = screen(&mut picker, 80, 5);
        assert!(
            rows[0].contains("Outlines: newest first  Tab A-Z  Up/Down  Enter open  Esc cancel"),
            "{:?}",
            rows
        );
        assert_eq!(&rows[1..4], ["  Z.OTL", "  middle.OtL", "  alpha.otl"]);
        assert_eq!(cursor, (2, 1));

        press(&mut picker, "down");
        assert_eq!(screen(&mut picker, 80, 5).1, (2, 2));
        press(&mut picker, "tab");
        let (rows, cursor) = screen(&mut picker, 80, 5);
        assert!(
            rows[0].contains("Outlines: A-Z  Tab newest first  Up/Down  Enter open  Esc cancel"),
            "{:?}",
            rows
        );
        assert_eq!(&rows[1..4], ["  alpha.otl", "  middle.OtL", "  Z.OTL"]);
        assert_eq!(cursor, (2, 2));
        press(&mut picker, "end");
        assert_eq!(screen(&mut picker, 80, 5).1, (2, 3));
        press(&mut picker, "home");
        assert_eq!(screen(&mut picker, 80, 5).1, (2, 1));

        press(&mut picker, "down");
        match press(&mut picker, "enter") {
            Some(StartupAction::Open(path)) => assert_eq!(path, dir.join("middle.OtL")),
            _ => panic!("expected the chosen outline"),
        }
        match press(&mut picker, "esc") {
            Some(StartupAction::Exit) => {}
            _ => panic!("expected exit"),
        }
    }

    #[test]
    fn startup_picker_shows_even_one_outline() {
        let (_temp, dir) = temp("single");
        write_at(&dir.join("only.OTL"), 100);
        let mut picker = StartupPicker::new(crate::file::outlines_in(&dir).unwrap());
        let (rows, cursor) = screen(&mut picker, 60, 4);
        assert!(rows[0].contains("Outlines: newest first"), "{:?}", rows);
        assert_eq!(rows[1], "  only.OTL");
        assert_eq!(cursor, (2, 1));
    }

    #[test]
    fn startup_picker_keeps_an_open_error_and_the_list_until_the_next_key() {
        let (_temp, dir) = temp("error");
        write_at(&dir.join("A.OTL"), 200);
        write_at(&dir.join("B.OTL"), 100);
        let mut picker = StartupPicker::new(crate::file::outlines_in(&dir).unwrap());
        picker.refuse("Cannot open A.OTL: invalid outline");
        let (rows, cursor) = screen(&mut picker, 80, 4);
        assert!(
            rows[0].contains("Cannot open A.OTL: invalid outline"),
            "{:?}",
            rows
        );
        assert_eq!(&rows[1..3], ["  A.OTL", "  B.OTL"]);
        assert_eq!(cursor, (2, 1));
        press(&mut picker, "down");
        let (rows, cursor) = screen(&mut picker, 80, 4);
        assert!(rows[0].contains("Outlines: newest first"), "{:?}", rows);
        assert_eq!(cursor, (2, 2));
    }

    #[test]
    fn selecting_applies_indent_and_parse_errors_release_the_lock() {
        let (_temp, dir) = temp("open");
        let path = dir.join("T.OTL");
        write_at(&path, 100);
        let mut app = open_selected(&path, 5).unwrap();
        app.name = "T.OTL".into();
        let drawn = draw(&mut app, 40, 9);
        assert_eq!(drawn.rows[1], "   A top");
        assert_eq!(drawn.rows[2], "        B mid");
        drop(app);

        let (writer, _) = OutlineFile::open(&path).unwrap();
        let view = open_selected(&path, 2).unwrap();
        assert!(view.file.read_only_reason().is_some());
        drop(view);
        drop(writer);

        let bad = dir.join("bad.OTL");
        fs::write(&bad, b"invalid").unwrap();
        let err = match open_selected(&bad, 2) {
            Ok(_) => panic!("invalid outline opened"),
            Err(err) => err,
        };
        assert!(err.starts_with("Cannot open bad.OTL:"), "{err}");
        let (next, _) = OutlineFile::open(&bad).unwrap();
        assert!(next.read_only_reason().is_none());
    }

    #[test]
    fn selecting_a_missing_outline_leaves_no_lock_sidecar() {
        let (_temp, dir) = temp("missing");
        let path = dir.join("Gone.OTL");
        write_at(&path, 100);
        let listed = crate::file::outlines_in(&dir).unwrap();
        assert_eq!(listed.len(), 1);
        fs::remove_file(&path).unwrap();
        let err = match open_selected(&listed[0].0, 2) {
            Ok(_) => panic!("missing outline opened"),
            Err(err) => err,
        };
        assert!(err.starts_with("Cannot open Gone.OTL:"), "{err}");
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }
}
