//! One ordinary save after the terminal has been out of focus for 30 seconds.
use super::*;
use crossterm::event::KeyEventKind;

const DELAY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Autosave {
    away: bool,
    deadline: Option<Instant>,
    pub(super) warning: Option<String>,
}

impl Autosave {
    pub(super) fn observe(&mut self, event: &Event, now: Instant) {
        match event {
            Event::FocusGained => self.away = false,
            Event::FocusLost if !self.away => self.away = true,
            Event::Key(key) if key.kind != KeyEventKind::Release => {}
            Event::Paste(_) => {}
            _ => return,
        }
        // A key or paste delivered in the background restarts the interval.
        // Repeated focus reports and resizes do not.
        self.deadline = (self.away && self.warning.is_none()).then_some(now + DELAY);
    }

    pub(super) fn wait(&self, now: Instant, limit: Duration) -> Duration {
        self.deadline
            .map_or(limit, |due| limit.min(due.saturating_duration_since(now)))
    }

    /// A save or switch clears file state. Focus belongs to the terminal.
    pub(super) fn reset_file(&mut self) {
        self.deadline = None;
        self.warning = None;
    }
}

impl App {
    /// Return true if the screen needs a redraw. A blocked deadline is
    /// consumed. Leaving a prompt or a date takes fresh input, which
    /// starts a new interval if the terminal is still away.
    pub(super) fn autosave_if_due(&mut self, now: Instant) -> bool {
        if self.autosave.deadline.is_none_or(|due| now < due) {
            return false;
        }
        self.autosave.deadline = None;
        if self.overlay().is_some()
            || self.asking.is_some()
            || self.query_review.is_some()
            || self.file.read_only_reason().is_some()
            || self.file.is_kept()
        {
            return false;
        }
        self.ed.set_clock(Clock::of((self.now)()));
        if !self.ed.ready_to_autosave() {
            return false;
        }
        self.save(AfterSave::Automatic, false);
        true
    }

    pub(super) fn pause_autosave(&mut self, reason: &str) {
        self.message.clear();
        self.autosave.deadline = None;
        let reason = reason.replace(char::is_control, "?");
        self.autosave.warning = Some(format!("Autosave off. {reason}. Save manually to resume."));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{app, draw, keys, OUTLINE};
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::fs;

    fn away(app: &mut App) -> bool {
        let t = Instant::now();
        app.autosave.observe(&Event::FocusGained, t);
        app.autosave.observe(&Event::FocusLost, t);
        app.autosave_if_due(t + DELAY)
    }

    fn down(kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Down,
            KeyModifiers::NONE,
            kind,
        ))
    }

    #[test]
    fn only_a_continuous_thirty_second_absence_saves_once() {
        let (mut app, scratch) = app("auto-focus");
        keys(&mut app, "x");
        let t = Instant::now();
        let sec = Duration::from_secs(1);
        assert!(!app.autosave_if_due(t + 60 * sec));
        let t = t + 60 * sec;
        app.autosave.observe(&Event::FocusLost, t);
        app.autosave.observe(&Event::FocusGained, t + 29 * sec);
        assert!(!app.autosave_if_due(t + 40 * sec));
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        let t = t + 50 * sec;
        app.autosave.observe(&Event::FocusLost, t);
        app.autosave.observe(&Event::Resize(40, 10), t + 10 * sec);
        app.autosave.observe(&Event::FocusLost, t + 15 * sec);
        app.autosave
            .observe(&down(KeyEventKind::Release), t + 20 * sec);
        let just_before = t + Duration::from_millis(29999);
        assert!(!app.autosave_if_due(just_before));
        assert_eq!(
            app.autosave.wait(just_before, sec),
            Duration::from_millis(1)
        );
        assert!(app.autosave_if_due(t + 30 * sec));
        assert!(!app.ed.changed() && app.message.is_empty());
        let saved = app.ed.to_otl().unwrap();
        assert_eq!(fs::read(&scratch.path).unwrap(), saved);
        assert!(!app.autosave_if_due(t + 120 * sec));
        keys(&mut app, "down c-k l");
        assert!(!away(&mut app));
        assert_eq!(fs::read(&scratch.path).unwrap(), saved);
        assert_eq!(scratch.kept(), [OUTLINE]);
    }

    #[test]
    fn background_input_restarts_the_delay_and_prompts_block_saving() {
        for (n, setup) in [
            "c-k",
            "f10",
            "f10 x",
            "c-q a",
            "c-q o",
            "f1",
            "a-t",
            "a-m",
            "a-f",
            "c-k q",
            "c-kp- c-y",
        ]
        .iter()
        .enumerate()
        {
            let (mut app, scratch) = app(&format!("auto-block-{n}"));
            keys(&mut app, "x");
            keys(&mut app, setup);
            assert!(!away(&mut app), "{setup}");
            assert!(app.ed.changed());
            assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        }
        let (mut app, scratch) = app("auto-paste");
        keys(&mut app, "x");
        app.paste("https://example.org/view?q=1");
        assert!(app.query_review.is_some());
        assert!(!away(&mut app));
        keys(&mut app, "esc");
        let mut now = Instant::now() + DELAY;
        for event in [
            down(KeyEventKind::Press),
            down(KeyEventKind::Repeat),
            Event::Paste("hello".into()),
        ] {
            app.autosave.observe(&event, now);
            now += Duration::from_secs(29);
            assert!(!app.autosave_if_due(now));
        }
        assert!(app.autosave_if_due(now + Duration::from_secs(1)));
        assert_eq!(scratch.kept(), [OUTLINE]);
    }

    #[test]
    fn an_open_note_in_a_hoist_saves_the_whole_file_and_keeps_undo() {
        let (mut app, scratch) = app("auto-note");
        keys(&mut app, "down a-[ f9 x");
        let before = app.ed.to_otl().unwrap();
        assert!(away(&mut app));
        assert_eq!(fs::read(&scratch.path).unwrap(), before);
        assert_eq!(scratch.kept(), [OUTLINE]);
        let reopened = Editor::from_otl(&before).unwrap();
        assert_eq!(reopened.headlines().len(), 7);
        assert_eq!(reopened.headlines()[1].note.as_deref(), Some(&b"x"[..]));
        assert!(app.ed.note().is_some() && app.ed.hoisted().is_some() && !app.ed.changed());
        keys(&mut app, "y a-bksp");
        assert_eq!(app.ed.to_otl().unwrap(), before);
        assert!(!app.ed.changed());
        keys(&mut app, "esc a-bksp");
        assert!(app.ed.changed() && app.ed.headlines()[1].note.is_none());
        keys(&mut app, "as-bksp");
        assert!(!app.ed.changed());
    }

    #[test]
    fn wait_for_date_expansion_and_keep_post_save_typing_separate() {
        let (mut app, scratch) = app("auto-date");
        keys(&mut app, "end space @ t o m o r r o w");
        let before = app.ed.to_otl().unwrap();
        assert!(!away(&mut app));
        assert_eq!(app.ed.to_otl().unwrap(), before);
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        keys(&mut app, "space a");
        assert!(away(&mut app));
        let saved = app.ed.current().unwrap().text.clone();
        keys(&mut app, "b a-bksp");
        assert_eq!(app.ed.current().unwrap().text, saved);
        assert!(!app.ed.changed());
        keys(&mut app, "x c-k q y");
        assert!(app.leaving);
        assert_eq!(
            Editor::from_otl(&fs::read(&scratch.path).unwrap())
                .unwrap()
                .current()
                .unwrap()
                .text,
            saved
        );
    }

    #[test]
    fn outside_change_pauses_until_a_confirmed_manual_save() {
        let (mut app, scratch) = app("auto-conflict");
        keys(&mut app, "x");
        let outside = Editor::new().to_otl().unwrap();
        fs::write(&scratch.path, &outside).unwrap();
        assert!(away(&mut app));
        assert!(app.ed.changed() && app.asking.is_none());
        assert!(draw(&mut app, 80, 6).rows[0].contains("File changed on disk"));
        keys(&mut app, "down y");
        assert!(draw(&mut app, 20, 3).rows[0].contains("Autosave off"));
        assert!(!away(&mut app));
        keys(&mut app, "c-k d");
        assert!(matches!(
            app.asking,
            Some(Asking::Overwrite(AfterSave::Stay))
        ));
        keys(&mut app, "n");
        assert!(!away(&mut app));
        assert_eq!(fs::read(&scratch.path).unwrap(), outside);
        assert!(scratch.kept().is_empty());
        keys(&mut app, "c-k d y");
        assert!(app.autosave.warning.is_none() && !app.ed.changed());
        assert_eq!(scratch.kept(), [outside]);
        keys(&mut app, "z");
        assert!(away(&mut app));
        assert_eq!(scratch.kept().len(), 2);
    }

    #[test]
    fn a_concurrent_publication_keeps_the_recovery_path_until_esc() {
        let (mut app, _scratch) = app("auto-displaced");
        let folder = app.file.folder().to_owned();
        keys(&mut app, "x");
        app.autosave.observe(&Event::FocusLost, Instant::now());
        let path = ".kbackup/T.OTL.20261221_114600-2";
        app.saved(true, Some(&folder.join(path)));
        assert!(!app.ed.changed() && app.autosave.deadline.is_none());
        let saved = app.ed.to_otl().unwrap();
        keys(&mut app, "down y c-4");
        app.paste("ignored");
        assert_eq!(app.ed.to_otl().unwrap(), saved);
        assert!(!app.leaving);
        app.autosave.observe(&Event::FocusGained, Instant::now());
        let narrow = draw(&mut app, 20, 3);
        assert_eq!(narrow.rows[1..].concat(), path);
        let full = draw(&mut app, 80, 6);
        assert!(full.rows[0].contains(&format!("Other edit kept at {path}")));
        keys(&mut app, "esc");
        assert!(app.asking.is_none());
        let tmp = format!(".{}.tmp", "a".repeat(48));
        app.saved(true, Some(&folder.join(&tmp)));
        assert!(draw(&mut app, 20, 3).rows[2].contains("Resize"));
        assert_eq!(draw(&mut app, 20, 6).rows[1..].concat(), tmp);
        keys(&mut app, "esc");
        let wide = format!("{}❤️.tmp", "a".repeat(19));
        app.saved(true, Some(&folder.join(&wide)));
        let narrow = draw(&mut app, 20, 3);
        assert_eq!(narrow.rows[1], "a".repeat(19));
        assert!(narrow.rows[2].starts_with("❤️") && narrow.rows[2].ends_with(".tmp"));
    }

    #[test]
    fn backup_failure_preserves_both_versions_and_disables_retries() {
        let (mut app, scratch) = app("auto-error");
        let blocked = scratch.dir.join(".kbackup");
        fs::write(&blocked, b"occupied").unwrap();
        keys(&mut app, "x");
        assert!(away(&mut app));
        assert!(app.ed.changed() && app.asking.is_none());
        assert!(draw(&mut app, 100, 8).rows[0].contains("no backup"));
        assert_eq!(fs::read(&blocked).unwrap(), b"occupied");
        fs::remove_file(&blocked).unwrap();
        assert!(!away(&mut app));
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        keys(&mut app, "c-k d");
        assert!(app.autosave.warning.is_none());
        assert_eq!(scratch.kept(), [OUTLINE]);
    }

    #[test]
    fn switch_resets_the_deadline_but_preserves_terminal_focus() {
        let (mut app, scratch) = app("auto-switch");
        let other = scratch.dir.join("other.OTL");
        fs::write(&other, OUTLINE).unwrap();
        let now = Instant::now();
        app.autosave.observe(&Event::FocusLost, now);
        keys(&mut app, "c-o enter");
        assert!(app.name.ends_with("other.OTL"));
        assert!(app.autosave.deadline.is_none());
        let edit = now + Duration::from_secs(15);
        app.autosave
            .observe(&Event::Key(KeyCode::Char('x').into()), edit);
        keys(&mut app, "x");
        assert!(!app.autosave_if_due(now + DELAY));
        assert_eq!(fs::read(&other).unwrap(), OUTLINE);
        assert!(app.autosave_if_due(edit + DELAY));
        assert_eq!(fs::read(&other).unwrap(), app.ed.to_otl().unwrap());
    }

    #[test]
    fn create_a_new_file_only_after_an_edit() {
        let (_writer, scratch) = app("auto-new");
        let new = scratch.dir.join("new.OTL");
        let (file, bytes) = OutlineFile::open(&new).unwrap();
        let mut app = App::new(bytes.as_deref(), file).unwrap();
        assert!(!away(&mut app));
        assert!(!new.exists());
        keys(&mut app, "n");
        assert!(away(&mut app));
        assert_eq!(fs::read(new).unwrap(), app.ed.to_otl().unwrap());
    }

    #[test]
    fn viewers_and_kept_versions_never_autosave() {
        let (mut writer, scratch) = app("auto-viewer");
        let (file, bytes) = OutlineFile::open(&scratch.path).unwrap();
        let mut viewer = App::new(bytes.as_deref(), file).unwrap();
        assert!(viewer.file.read_only_reason().is_some());
        viewer.ed.set_changed(true);
        assert!(!away(&mut viewer));
        assert!(viewer.autosave.warning.is_none());
        keys(&mut writer, "x c-k d");
        let old = fs::read_dir(scratch.dir.join(".kbackup"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let (file, bytes) = OutlineFile::open(&old).unwrap();
        let mut backup = App::new(bytes.as_deref(), file).unwrap();
        keys(&mut backup, "y");
        assert!(backup.ed.changed() && !away(&mut backup));
        assert!(backup.autosave.warning.is_none());
        assert_eq!(fs::read(old).unwrap(), OUTLINE);
    }
}
