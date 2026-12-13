//! Editor commands, their accepted arguments and the session's key assignments.
//! Prompts and confirmation dialogs have their own input grammar. Neither can
//! fall through to an editor command.

use crate::key::{Base, Key, KeyGroup};
use crate::outline::{cp437_byte, screen_char};
use std::sync::{Arc, LazyLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Outline,
    Note,
}

/// The shape of the pending argument. A literal edited down to zero
/// characters is still Text. Triple Arg is a prefix without an operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Bare,
    Empty,
    Text,
    Selection,
    Stream,
    Triple,
}

// Keep the identifier, accepted forms, default aliases and F1 description
// together. The two layouts below determine where a function is available.
macro_rules! commands {
    ($($name:ident [$($form:ident),+] $keys:literal $help:literal;)*) => {
        /// Stable editor function names, independent of their key assignments.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Command { $($name),* }

        impl Command {
            pub fn name(self) -> &'static str {
                match self { $(Self::$name => stringify!($name)),* }
            }

            pub fn forms(self, view: View) -> Vec<Form> {
                let mut forms = match self { $(Self::$name => vec![$(Form::$form),+]),* };
                if view == View::Outline {
                    forms.retain(|f| *f != Form::Stream);
                }
                forms
            }

            fn defaults(self) -> (&'static str, &'static str) {
                match self { $(Self::$name => ($keys, $help)),* }
            }
        }
    };
}

commands! {
    PreviousHeadline [Bare] "up" "Go to Previous Headline";
    NextHeadline [Bare] "down" "Go to Next Headline";
    PreviousScreen [Bare] "pgup" "Go to Previous Screen";
    NextScreen [Bare] "pgdn" "Go to Next Screen";
    StartOfWindow [Bare] "c-home" "Go to Start of Window";
    EndOfWindow [Bare] "c-end" "Go to End of Window";
    StartOfFile [Bare] "c-pgup" "Go to Start of File";
    EndOfFile [Bare] "c-pgdn" "Go to End of File";
    PreviousPosition [Bare] "c-q p" "Go to Previous Position";
    StartOfBlock [Bare] "c-q b" "Go to Start of Block";
    EndOfBlock [Bare] "c-q k" "Go to End of Block";
    ScrollUp [Bare] "c-w" "Scroll Up";
    ScrollDown [Bare] "c-z" "Scroll Down";
    PreviousChar [Bare, Empty, Selection, Stream] "left" "Go to Previous Character";
    NextChar [Bare, Empty, Selection, Stream] "right" "Go to Next Character";
    PreviousWord [Bare] "c-a" "Go to Previous Word";
    NextWord [Bare] "c-f" "Go to Next Word";
    StartOfLine [Bare] "home" "Go to Start of Line";
    EndOfLine [Bare] "end" "Go to End of Line";
    InsertTab [Bare] "c-i" "Insert Tab";
    Date [Bare] "c-d" "Insert Time & Date at Cursor";
    DateAtEnd [Bare] "c-q u" "Insert Time & Date at End of File";
    InsertHeadline [Bare] "enter" "Insert Headline Current Level";
    InsertHeadlineDeeper [Bare] "a-enter" "Insert Headline Deeper Level";
    DeletePreviousChar [Bare] "bksp" "Delete Previous Character";
    DeleteChar [Bare] "del" "Delete Character";
    DeleteWord [Bare] "c-t" "Delete Word";
    DeleteRest [Bare] "c-q y" "Delete rest of line";
    DeleteHeadline [Bare] "c-y" "Delete Headline";
    Undo [Bare] "a-bksp" "Undo last change";
    Redo [Bare] "as-bksp" "Redo it";
    Hoist [Bare] "a-[" "Hoist Headline: work in it alone";
    HoistBlock [Bare] "c-k [" "Hoist the block's headlines";
    Unhoist [Bare] "a-]" "Leave the hoist";
    OpenOneLevel [Bare] "kp+, a-=" "Headline Open One Level";
    CloseOneLevel [Bare] "kp-, a--" "Headline Close One Level";
    OpenAllLevels [Bare] "c-kp+, ca-=" "Headline Open All Levels";
    CloseAllLevels [Bare] "c-kp-, ca--" "Headline Close All Levels";
    Promote [Bare] "c-left, s-tab" "Headline Promote";
    Demote [Bare] "c-right, tab" "Headline Demote";
    MoveUp [Bare] "c-up" "Headline Move Up";
    MoveDown [Bare] "c-down" "Headline Move Down";
    Note [Bare] "F9, kp*" "Insert Attached Note";
    PreviousNote [Bare] "c-q w" "Go to Previous Attached Note";
    NextNote [Bare] "c-q z" "Go to Next Attached Note";
    OpenLink [Bare, Empty, Text, Selection] "a-u" "Open URL or WikiWord (Arg)";
    Back [Bare] "a-left" "Go back to the previous link";
    Forward [Bare] "a-right" "Go forward again";
    FindForward [Bare, Empty, Text, Selection] "F3" "Find forward";
    FindBackward [Bare, Empty, Text, Selection] "F4" "Find backward";
    SearchReplace [Bare] "c-q a" "Search Replace";
    SearchOptions [Bare] "c-q o" "Search Options";
    MarkLine [Bare] "c-k l" "Block Mark Line";
    MarkStart [Bare] "F7" "Block Mark Start";
    MarkEnd [Bare] "F8" "Block Mark End";
    MarkHide [Bare] "c-k h" "Block Mark Hide/Display";
    BlockCopy [Bare] "c-k c" "Block Copy";
    BlockTransfer [Bare] "c-k v" "Block Transfer";
    BlockDelete [Bare] "c-k y" "Block Delete";
    WriteBlock [Bare] "c-k w" "Block Write to a new .OTL file";
    Arg [Bare, Empty, Text, Selection, Stream] "kp-center, F10" "Arg (twice for regex find)";
    LastText [Bare, Empty, Selection] "a-d" "Lasttext: edit last Arg or selection";
    Cut [Selection, Stream] "c-x" "With Arg: cut selected text";
    Copy [Selection, Stream] "kp+, as-c" "With Arg: copy selected text";
    Insert [Bare, Empty, Text, Selection, Stream] "ins" "Paste session text or fill Arg";
    Export [Bare, Selection, Stream] "c-c" "Selection or clipboard to desktop";
    Import [Bare] "c-v" "Desktop to session clipboard";
    ClipText [Bare, Empty] "a-y" "Cliptext: desktop first line as Arg";
    MarkDone [Bare] "a-x" "Mark headline done, or not done";
    Filters [Bare] "a-f" "Filter headlines by their tags";
    FilterAgain [Bare] "a-r" "Filter again";
    OpenTarget [Bare, Empty, Text, Selection] "F2" "Open target at cursor (or Arg)";
    Reverse [Bare, Selection] "c-s" "Swap or reverse selection";
    OpenOutline [Bare, Empty, Text, Selection] "c-o" "Open outline (list or Arg filename)";
    Save [Bare, Triple] "c-k d" "Save outline";
    Lost [Bare] "a-h" "Bring back what a save took away";
    Exit [Bare] "c-4" "Save changes and exit";
    ExitHint [Bare] "esc" "Show the exit key";
    Abandon [Bare] "c-k q" "Leave without saving";
    Tell [Bare] "a-t" "Tell what a key does";
    Help [Bare] "F1" "This list of keys";
    PreviousLine [Bare] "up" "Go to Previous Line";
    NextLine [Bare] "down" "Go to Next Line";
    StartOfNote [Bare] "c-pgup" "Go to Start of Note";
    EndOfNote [Bare] "c-pgdn" "Go to End of Note";
    NewLine [Bare] "enter" "New Line";
    Tab [Bare] "tab, c-i" "Tab, to under the line above";
    DeleteLine [Bare] "c-y" "Delete Line";
    CloseNote [Bare] "esc" "Close the note";
}

use Command::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Chord {
    first: Option<Key>,
    key: Key,
}

impl Chord {
    fn new(first: Option<Key>, mut key: Key) -> Self {
        // SKPlus accepts either case and an optional Ctrl on the second letter.
        if first.is_some() && !key.alt {
            if let Base::Char(c) = key.base {
                key = Key::new(Base::Char(c.to_ascii_lowercase()), false, false, false);
            }
        }
        Self { first, key }
    }

    fn parse(name: &str) -> Option<Self> {
        let (first, last) = match name.split_once(' ') {
            Some((a, b)) => (Some(Key::parse(a)?), b),
            None => (None, name),
        };
        Some(Self::new(first, Key::parse(last)?))
    }

    fn label(self) -> String {
        match self.first {
            Some(first) => format!("{first} {}", self.key),
            None => self.key.to_string(),
        }
    }
}

/// One row in Help. Multiple aliases can invoke the same function.
/// The same key can occur in two rows if the arguments are disjoint.
#[derive(Debug, Clone)]
struct Row {
    group: &'static str,
    command: Command,
    forms: Vec<Form>,
    keys: Vec<Chord>,
    description: &'static str,
}

type Group = (&'static str, &'static [Command]);

#[derive(Debug, Clone)]
struct Map {
    view: View,
    rows: Vec<Row>,
    help: Vec<KeyGroup>,
}

impl Map {
    fn build(view: View, groups: &[Group]) -> Self {
        let mut map = Self {
            view,
            rows: Vec::new(),
            help: Vec::new(),
        };
        for &(group, commands) in groups {
            for &command in commands {
                let (keys, description) = command.defaults();
                // The extra prefix invokes the same Save command in both
                // views. Only the outline has the SKPlus two-key shortcut.
                if command == Save {
                    map.add(group, Save, &[Form::Triple], "F2", description);
                    if view == View::Note {
                        continue;
                    }
                    map.add(group, Save, &[Form::Bare], keys, description);
                } else {
                    map.add(group, command, &command.forms(view), keys, description);
                }
            }
        }
        map.make_help();
        map
    }

    fn add(
        &mut self,
        group: &'static str,
        command: Command,
        forms: &[Form],
        names: &str,
        description: &'static str,
    ) {
        assert!(forms.iter().all(|f| command.forms(self.view).contains(f)));
        let keys = self
            .parse_keys(forms, names, None)
            .expect("invalid default assignment");
        self.rows.push(Row {
            group,
            command,
            forms: forms.to_vec(),
            keys,
            description,
        });
    }

    fn parse_keys(
        &self,
        forms: &[Form],
        names: &str,
        replacing: Option<Command>,
    ) -> Result<Vec<Chord>, String> {
        let mut keys = Vec::new();
        for name in names.split(", ") {
            let chord = Chord::parse(name).ok_or_else(|| format!("Invalid key: {name}"))?;
            if forms.iter().any(|f| *f != Form::Bare)
                && chord.first.unwrap_or(chord.key) == Key::new(Base::Esc, false, false, false)
            {
                return Err("Esc cancels Arg".into());
            }
            let conflicts = |other: &Chord| {
                other == &chord
                    || (other.first.is_none() && chord.first == Some(other.key))
                    || (chord.first.is_none() && other.first == Some(chord.key))
            };
            if keys.iter().any(conflicts)
                || self.rows.iter().any(|row| {
                    Some(row.command) != replacing
                        && forms.iter().any(|form| row.forms.contains(form))
                        && row.keys.iter().any(conflicts)
                })
            {
                return Err(format!("Conflicting assignment: {name}"));
            }
            keys.push(chord);
        }
        Ok(keys)
    }

    fn assign(&mut self, command: Command, forms: &[Form], names: &str) -> Result<(), String> {
        let supported = command.forms(self.view);
        if forms.is_empty()
            || forms
                .iter()
                .enumerate()
                .any(|(i, form)| !supported.contains(form) || forms[..i].contains(form))
        {
            return Err(format!("Unsupported arguments for {}", command.name()));
        }
        let Some(index) = self.rows.iter().position(|row| row.command == command) else {
            return Err(format!("{} is unavailable in this view", command.name()));
        };
        let keys = self.parse_keys(forms, names, Some(command))?;
        // Validate first. An unsuccessful change must leave both dispatch
        // and Help untouched. Split a row only when its bindings diverge.
        let new = Row {
            command,
            forms: forms.to_vec(),
            keys,
            group: self.rows[index].group,
            description: self.rows[index].description,
        };
        for row in self.rows.iter_mut().filter(|r| r.command == command) {
            row.forms.retain(|f| !forms.contains(f));
        }
        self.rows.retain(|r| !r.forms.is_empty());
        if let Some(same) = self
            .rows
            .iter_mut()
            .find(|row| row.command == command && row.keys == new.keys)
        {
            same.forms.extend_from_slice(forms);
        } else {
            self.rows.insert(index, new);
        }
        self.make_help();
        Ok(())
    }

    fn make_help(&mut self) {
        self.help.clear();
        for row in &self.rows {
            if self.help.last().is_none_or(|g| g.title != row.group) {
                self.help.push(KeyGroup {
                    title: row.group,
                    commands: Vec::new(),
                });
            }
            let qualifier = if row.forms == [Form::Triple] {
                "Arg x3 ".to_owned()
            } else if row.forms.len() != row.command.forms(self.view).len()
                && row.forms != [Form::Bare]
            {
                let forms = row
                    .forms
                    .iter()
                    .map(|form| format!("{form:?}"))
                    .collect::<Vec<_>>()
                    .join("/");
                format!("{forms} ")
            } else {
                String::new()
            };
            let labels = row
                .keys
                .iter()
                .map(|key| format!("{qualifier}{}", key.label()))
                .collect::<Vec<_>>()
                .join(", ");
            let description = match (row.command, row.forms.as_slice()) {
                (Reverse, [Form::Bare]) => "Swap adjacent characters",
                (Reverse, [Form::Selection]) => "Reverse selected text",
                (Save, [Form::Triple]) => "Save whole outline",
                _ => row.description,
            };
            self.help
                .last_mut()
                .unwrap()
                .commands
                .push((labels, description));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Input {
    Modal,
    Run(Command),
    Prefix(DatePolicy),
    Type(char),
    Unknown,
    Invalid(Command),
    Field,
    Cancel,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatePolicy {
    Keep,
    Before,
    OnLeaving,
}

impl Input {
    /// An operand must see the original text. Directional find with
    /// an argument expands its date after capturing the search term.
    pub(crate) fn date_policy(self, form: Form) -> DatePolicy {
        match self {
            Self::Prefix(policy) => policy,
            Self::Run(Save) => DatePolicy::Before,
            _ if form != Form::Bare => DatePolicy::Keep,
            Self::Run(
                Arg | LastText | ClipText | OpenTarget | OpenOutline | Reverse | Insert | Export
                | Import | Undo | Redo | ExitHint | Tell,
            ) => DatePolicy::Keep,
            Self::Type(_)
            | Self::Run(PreviousChar | NextChar | DeleteChar | DeletePreviousChar) => {
                DatePolicy::OnLeaving
            }
            _ => DatePolicy::Before,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Keymap {
    outline: Map,
    note: Map,
}

static DEFAULTS: LazyLock<Arc<Keymap>> = LazyLock::new(|| {
    Arc::new(Keymap {
        outline: Map::build(View::Outline, OUTLINE),
        note: Map::build(View::Note, NOTE),
    })
});

impl Keymap {
    pub(crate) fn defaults() -> Arc<Self> {
        Arc::clone(&DEFAULTS)
    }

    fn map(&self, view: View) -> &Map {
        match view {
            View::Outline => &self.outline,
            View::Note => &self.note,
        }
    }

    /// Replace aliases for the requested forms only. Pass command.forms(view)
    /// to assign a single set of keys for every form the function accepts.
    pub fn rebind(
        &mut self,
        view: View,
        command: Command,
        forms: &[Form],
        names: &str,
    ) -> Result<(), String> {
        let map = match view {
            View::Outline => &mut self.outline,
            View::Note => &mut self.note,
        };
        map.assign(command, forms, names)
    }

    pub(crate) fn help(&self, view: View) -> &[KeyGroup] {
        &self.map(view).help
    }

    pub fn label(&self, view: View, command: Command, form: Form) -> Option<String> {
        self.map(view)
            .rows
            .iter()
            .find(|row| row.command == command && row.forms.contains(&form))
            .map(|row| row.keys[0].label())
    }

    /// Describe the actual assignments in this view, including keys shared
    /// by several commands. Keep a two-key sequence local to the question.
    pub fn tell(&self, view: View, pending: &mut Option<Key>, key: Key) -> String {
        let first = pending.take();
        let label = Chord::new(first, key).label();
        let mut descriptions = Vec::new();
        let mut commands: Vec<(Command, Vec<&str>)> = Vec::new();
        for (form, name) in [
            (Form::Bare, "bare"),
            (Form::Empty, "empty Arg"),
            (Form::Text, "text"),
            (Form::Selection, "selection"),
            (Form::Stream, "stream"),
            (Form::Triple, "Arg x3"),
        ] {
            match self.resolve(view, form, first, key) {
                Input::Run(cmd) => {
                    if let Some((_, forms)) = commands.iter_mut().find(|(c, _)| *c == cmd) {
                        forms.push(name);
                    } else {
                        commands.push((cmd, vec![name]));
                    }
                }
                Input::Prefix(_) => *pending = Some(key),
                Input::Type(c) => descriptions.push(match cp437_byte(c) {
                    Some(byte) => format!("type {:?} (bare)", screen_char(byte)),
                    None => "unsupported character (bare)".to_owned(),
                }),
                Input::Ignore => descriptions.push("ignored (bare)".to_owned()),
                _ => {}
            }
        }
        for (cmd, forms) in commands {
            descriptions.push(format!("{} ({})", cmd.name(), forms.join(", ")));
        }
        if pending.is_some() {
            descriptions.push("Press the second key".to_owned());
        } else if descriptions.is_empty() {
            descriptions.push("unassigned".to_owned());
        }
        format!("{label}  {}", descriptions.join("  "))
    }

    /// A modal list can borrow a subset of the editor commands. Keep
    /// its prefix local so a canceled dialog cannot affect the document.
    pub fn list_command(
        &self,
        view: View,
        form: Form,
        pending: &mut Option<Key>,
        key: Key,
        allowed: &[Command],
    ) -> Option<Command> {
        let chord = Chord::new(pending.take(), key);
        match self.lookup(view, form, chord, |cmd| allowed.contains(&cmd)) {
            Input::Run(command) => Some(command),
            Input::Prefix(_) => {
                *pending = Some(key);
                None
            }
            _ => None,
        }
    }

    fn lookup(
        &self,
        view: View,
        form: Form,
        chord: Chord,
        allowed: impl Fn(Command) -> bool,
    ) -> Input {
        let mut rejected = Input::Unknown;
        let mut prefix = None;
        for row in &self.map(view).rows {
            if !allowed(row.command) {
                continue;
            }
            let accepts = row.forms.contains(&form);
            if accepts
                && chord.first.is_none()
                && row.keys.iter().any(|c| c.first == Some(chord.key))
            {
                // Expand a date on the first key only if every possible
                // completion expands it. Otherwise wait for the command.
                if Input::Run(row.command).date_policy(form) != DatePolicy::Before {
                    return Input::Prefix(DatePolicy::Keep);
                }
                prefix = Some(Input::Prefix(DatePolicy::Before));
            }
            if row.keys.contains(&chord) {
                if accepts {
                    return Input::Run(row.command);
                }
                // Prefer a diagnostic about the missing operand to a
                // generic refusal for an unrelated immediate command.
                if form != Form::Bare
                    && row
                        .forms
                        .iter()
                        .any(|f| !matches!(f, Form::Bare | Form::Triple))
                {
                    rejected = Input::Invalid(row.command);
                }
            }
        }
        prefix.unwrap_or(rejected)
    }

    pub(crate) fn resolve(&self, view: View, form: Form, first: Option<Key>, key: Key) -> Input {
        let chord = Chord::new(first, key);
        let plain = first.is_none() && !(key.ctrl || key.alt || key.shift);
        if form != Form::Bare && plain && key.base == Base::Esc {
            return Input::Cancel;
        }
        let result = self.lookup(view, form, chord, |_| true);
        if matches!(result, Input::Prefix(_) | Input::Run(_)) {
            return result;
        }
        // SKPlus compatibility defaults only. A custom binding in the
        // outline must never consume a keystroke in an open note.
        if form == Form::Bare && view == View::Note && first.is_none() {
            if key == Key::new(Base::Char('k'), true, false, false) {
                return Input::Prefix(DatePolicy::Before);
            }
            if plain && key.base == Base::F(9) {
                return Input::Ignore;
            }
        }
        // The keypad copy shortcut asks for a selection after empty Arg.
        // Printable keys assigned only to selections still start literals.
        if form == Form::Empty
            && plain
            && key.base == Base::Keypad('+')
            && result == Input::Invalid(Copy)
        {
            return result;
        }
        if plain && matches!(form, Form::Empty | Form::Text) {
            return Input::Field;
        }
        if plain && form == Form::Bare {
            if let Base::Char(c) | Base::Keypad(c) = key.base {
                return Input::Type(c);
            }
        }
        result
    }
}

const OUTLINE: &[Group] = &[
    (
        "Moving",
        &[
            PreviousHeadline,
            NextHeadline,
            PreviousScreen,
            NextScreen,
            StartOfWindow,
            EndOfWindow,
            StartOfFile,
            EndOfFile,
            PreviousPosition,
            StartOfBlock,
            EndOfBlock,
            ScrollUp,
            ScrollDown,
            PreviousChar,
            NextChar,
            PreviousWord,
            NextWord,
            StartOfLine,
            EndOfLine,
        ],
    ),
    (
        "Inserting",
        &[
            InsertTab,
            Date,
            DateAtEnd,
            InsertHeadline,
            InsertHeadlineDeeper,
        ],
    ),
    (
        "Deleting",
        &[
            DeletePreviousChar,
            DeleteChar,
            DeleteWord,
            DeleteRest,
            DeleteHeadline,
        ],
    ),
    ("Undo", &[Undo, Redo]),
    ("Hoist", &[Hoist, HoistBlock, Unhoist]),
    (
        "Headlines",
        &[
            OpenOneLevel,
            CloseOneLevel,
            OpenAllLevels,
            CloseAllLevels,
            Promote,
            Demote,
            MoveUp,
            MoveDown,
        ],
    ),
    (
        "Notes",
        &[Note, PreviousNote, NextNote, OpenLink, Back, Forward],
    ),
    (
        "Searching",
        &[FindForward, FindBackward, SearchReplace, SearchOptions],
    ),
    (
        "Block",
        &[
            MarkLine,
            MarkStart,
            MarkEnd,
            MarkHide,
            BlockCopy,
            BlockTransfer,
            BlockDelete,
            WriteBlock,
        ],
    ),
    (
        "Clipboard",
        &[Arg, LastText, Cut, Copy, Insert, Export, Import, ClipText],
    ),
    ("Tags", &[MarkDone, Filters, FilterAgain]),
    (
        "File",
        &[
            OpenTarget,
            Reverse,
            OpenOutline,
            Save,
            Lost,
            Exit,
            ExitHint,
            Abandon,
            Tell,
            Help,
        ],
    ),
];

const NOTE: &[Group] = &[
    (
        "Moving in a note",
        &[
            PreviousLine,
            NextLine,
            PreviousScreen,
            NextScreen,
            StartOfWindow,
            EndOfWindow,
            StartOfNote,
            EndOfNote,
            PreviousPosition,
            ScrollUp,
            ScrollDown,
            PreviousChar,
            NextChar,
            PreviousWord,
            NextWord,
            StartOfLine,
            EndOfLine,
        ],
    ),
    ("Inserting", &[Date, NewLine, Tab]),
    (
        "Deleting",
        &[
            DeletePreviousChar,
            DeleteChar,
            DeleteWord,
            DeleteRest,
            DeleteLine,
        ],
    ),
    ("Undo", &[Undo, Redo]),
    (
        "Searching",
        &[FindForward, FindBackward, SearchReplace, SearchOptions],
    ),
    (
        "Notes",
        &[
            CloseNote,
            Exit,
            Export,
            Import,
            ClipText,
            Arg,
            LastText,
            Cut,
            Copy,
            Insert,
            OpenLink,
            OpenTarget,
            Save,
            Reverse,
            OpenOutline,
            Back,
            Forward,
            PreviousNote,
            NextNote,
            Tell,
            Help,
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_alias_resolves_in_each_declared_form() {
        let map = Keymap::defaults();
        for view in [View::Outline, View::Note] {
            for row in &map.map(view).rows {
                for &form in &row.forms {
                    for chord in &row.keys {
                        if let Some(first) = chord.first {
                            assert!(matches!(
                                map.resolve(view, form, None, first),
                                Input::Prefix(_)
                            ));
                        }
                        assert_eq!(
                            map.resolve(view, form, chord.first, chord.key),
                            Input::Run(row.command),
                            "{view:?} {form:?} {}",
                            chord.label()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn reassignment_by_form_keeps_help_and_other_forms_in_sync() {
        let mut map = Keymap::defaults();
        let map = Arc::make_mut(&mut map);
        let view = View::Outline;
        map.rebind(view, Reverse, &[Form::Selection], "c-esc")
            .unwrap();
        let rows = |map: &Keymap| {
            map.help(view)
                .iter()
                .flat_map(|group| group.commands.clone())
                .collect::<Vec<_>>()
        };
        assert!(rows(map).contains(&("Selection c-esc".to_owned(), "Reverse selected text")));
        assert!(rows(map).contains(&("c-s".to_owned(), "Swap adjacent characters")));
        assert_eq!(
            map.resolve(view, Form::Selection, None, Key::parse("c-esc").unwrap()),
            Input::Run(Reverse)
        );
        assert_eq!(
            map.resolve(view, Form::Selection, None, Key::parse("esc").unwrap()),
            Input::Cancel
        );
        map.rebind(view, Reverse, &[Form::Selection], "c-s")
            .unwrap();
        assert_eq!(map.help(view), DEFAULTS.help(view));
        map.rebind(view, Copy, &[Form::Selection], "F6").unwrap();
        assert!(map.label(view, Copy, Form::Stream).is_none());
        assert!(map.label(View::Note, Copy, Form::Stream).is_some());
        assert!(rows(map).iter().all(|(label, _)| !label.contains("Stream")));
    }

    #[test]
    fn bad_assignments_preserve_the_previous_keys_and_help() {
        use Form::*;
        let mut map = Keymap::defaults();
        let map = Arc::make_mut(&mut map);
        let view = View::Outline;
        let help = map.help(view).to_vec();
        for (command, form, keys) in [
            (Exit, Bare, "c-k"),
            (Exit, Bare, "F3 x"),
            (Exit, Bare, "c-k c-d"),
            (Exit, Bare, "F6, c-k D"),
            (Exit, Bare, "F6, f6"),
            (Exit, Bare, "F6, F6 a"),
            (Exit, Bare, "F6 x y"),
            (Exit, Bare, "bad"),
            (Exit, Text, "F6"),
            (Cut, Stream, "F6"),
            (CloseNote, Bare, "F6"),
            (Reverse, Empty, "c-s"),
            (FindForward, Empty, "esc"),
        ] {
            assert!(map.rebind(view, command, &[form], keys).is_err(), "{keys}");
            assert_eq!(map.help(view), help);
            assert_eq!(
                map.resolve(view, Bare, None, Key::parse("c-4").unwrap()),
                Input::Run(Exit)
            );
        }
    }
}
