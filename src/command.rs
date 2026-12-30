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

/// What the user supplied, before the command interprets it. A literal
/// edited down to zero characters is still TEXTARG. An empty third Arg
/// has its own key assignments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    NoArg,
    NullArg,
    TextArg,
    BoxArg,
    StreamArg,
    NullArg3,
}

// k_edit's command declarations distinguish two ways of taking a NULLARG
// or a one-line BOXARG. They share the same input for key assignment, even
// when a command uses the word at the cursor or the selection as text.
const NOARG: (Form, &str) = (Form::NoArg, "NOARG");
const NULLARG: (Form, &str) = (Form::NullArg, "NULLARG");
const NULLEOW: (Form, &str) = (Form::NullArg, "NULLEOW");
const TEXTARG: (Form, &str) = (Form::TextArg, "TEXTARG");
const BOXARG: (Form, &str) = (Form::BoxArg, "BOXARG");
const BOXSTR: (Form, &str) = (Form::BoxArg, "BOXSTR");
const STREAMARG: (Form, &str) = (Form::StreamArg, "STREAMARG");
const NULLARG_X3: (Form, &str) = (Form::NullArg3, "NULLARG x3");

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

            fn arguments(self) -> &'static [(Form, &'static str)] {
                match self { $(Self::$name => &[$($form),+]),* }
            }

            fn defaults(self) -> (&'static str, &'static str) {
                match self { $(Self::$name => ($keys, $help)),* }
            }
        }
    };
}

commands! {
    PreviousHeadline [NOARG] "up" "Go to Previous Headline";
    NextHeadline [NOARG] "down" "Go to Next Headline";
    PreviousScreen [NOARG, NULLARG, BOXARG, STREAMARG] "pgup" "Go to Previous Screen";
    NextScreen [NOARG, NULLARG, BOXARG, STREAMARG] "pgdn" "Go to Next Screen";
    StartOfWindow [NOARG, NULLARG, BOXARG, STREAMARG] "c-home" "Go to Start of Window";
    EndOfWindow [NOARG, NULLARG, BOXARG, STREAMARG] "c-end" "Go to End of Window";
    StartOfFile [NOARG] "c-pgup" "Go to Start of File";
    EndOfFile [NOARG] "c-pgdn" "Go to End of File";
    PreviousPosition [NOARG] "c-q p" "Go to Previous Position";
    StartOfBlock [NOARG] "c-q b" "Go to Start of Block";
    EndOfBlock [NOARG] "c-q k" "Go to End of Block";
    ScrollUp [NOARG] "c-w" "Scroll Up";
    ScrollDown [NOARG] "c-z" "Scroll Down";
    PreviousChar [NOARG, NULLARG, BOXARG, STREAMARG] "left" "Go to Previous Character";
    NextChar [NOARG, NULLARG, BOXARG, STREAMARG] "right" "Go to Next Character";
    PreviousWord [NOARG, NULLARG, BOXARG, STREAMARG] "c-left, c-a" "Go to Previous Word";
    NextWord [NOARG, NULLARG, BOXARG, STREAMARG] "c-right, c-f" "Go to Next Word";
    StartOfLine [NOARG, NULLARG, BOXARG, STREAMARG] "home" "Go to Start of Line";
    EndOfLine [NOARG, NULLARG, BOXARG, STREAMARG] "end" "Go to End of Line";
    Date [NOARG] "c-d" "Insert Time & Date at Cursor";
    InsertHeadline [NOARG] "enter" "Split Headline at Cursor";
    InsertHeadlineDeeper [NOARG] "a-enter" "Insert Empty Child Headline";
    DeletePreviousChar [NOARG] "bksp" "Delete Previous Character";
    DeleteChar [NOARG, BOXARG, STREAMARG] "del" "Delete character or selection";
    DeletePreviousWord [NOARG] "c-bksp" "Delete Word Backward";
    DeleteWord [NOARG] "c-del" "Delete Word Forward";
    DeleteHeadline [NOARG] "c-y" "Delete Headline";
    Undo [NOARG] "a-bksp" "Undo last change";
    Redo [NOARG] "as-bksp" "Redo it";
    Hoist [NOARG] "a-[" "Hoist Headline: work in it alone";
    HoistBlock [NOARG] "c-k [" "Hoist the block's headlines";
    Unhoist [NOARG] "a-]" "Leave the hoist";
    OpenOneLevel [NOARG] "kp+, a-=" "Headline Open One Level";
    CloseOneLevel [NOARG] "kp-, a--" "Headline Close One Level";
    OpenAllLevels [NOARG] "c-kp+, ca-=" "Headline Open All Levels";
    CloseAllLevels [NOARG] "c-kp-, ca--" "Headline Close All Levels";
    Promote [NOARG] "s-tab" "Headline Promote";
    Demote [NOARG] "tab" "Headline Demote";
    MoveUp [NOARG] "c-up" "Headline Move Up";
    MoveDown [NOARG] "c-down" "Headline Move Down";
    MoveUnderRoot [NOARG, NULLARG] "a-m" "Move branch under root (Arg follows)";
    Note [NOARG] "F9, kp*" "Open/Create Attached Note";
    PreviousNote [NOARG] "c-q w" "Go to Previous Attached Note";
    NextNote [NOARG] "c-q z" "Go to Next Attached Note";
    Back [NOARG] "a-left" "Go back in WikiWord history";
    Forward [NOARG] "a-right" "Go forward in WikiWord history";
    FindForward [NOARG, TEXTARG, NULLEOW, BOXSTR] "F3" "Find forward";
    FindBackward [NOARG, TEXTARG, NULLEOW, BOXSTR] "F4" "Find backward";
    SearchReplace [NOARG] "c-q a" "Search Replace";
    SearchOptions [NOARG] "c-q o" "Search Options";
    MarkLine [NOARG] "c-k l" "Block Mark Line";
    MarkStart [NOARG] "F7" "Block Mark Start";
    MarkEnd [NOARG] "F8" "Block Mark End";
    MarkHide [NOARG] "c-k h" "Block Mark Hide/Display";
    BlockCopy [NOARG] "c-k c" "Block Copy";
    BlockTransfer [NOARG] "c-k v" "Block Transfer";
    BlockDelete [NOARG] "c-k y" "Block Delete";
    WriteBlock [NOARG] "c-k w" "Export block, hoist or outline to .otl";
    Arg [NOARG, NULLARG, TEXTARG, BOXARG, STREAMARG] "kp-center, F10" "Arg (twice for regex find)";
    LastText [NOARG, NULLARG, BOXARG] "a-d" "Lasttext: edit last Arg or selection";
    Cut [BOXARG, STREAMARG] "kp-, as-x" "Cut selection to session clipboard";
    Copy [BOXARG, STREAMARG] "kp+, as-c" "Copy selection to session clipboard";
    Insert [NOARG, NULLARG, TEXTARG, BOXARG, STREAMARG] "ins" "Paste session text into outline or Arg";
    Export [NOARG, BOXARG, STREAMARG] "c-c" "Selection or session text → desktop";
    Import [NOARG] "c-v" "Desktop → session clipboard (no paste)";
    ClipText [NOARG, NULLARG] "a-y" "Cliptext: desktop first line as Arg";
    MarkDone [NOARG] "a-x" "Mark headline done, or not done";
    Filters [NOARG] "a-f" "Filter headlines by their tags";
    FilterAgain [NOARG] "a-r" "Filter again";
    OpenTarget [NOARG, TEXTARG, NULLEOW, BOXSTR] "F2" "Open URL, file or WikiWord";
    Unlink [NOARG] "a-u" "Unlink: keep label as plain text";
    EditLink [NOARG] "a-e" "Edit hidden link URL";
    RevealLinks [NOARG] "a-v" "Show/hide [label] URLs";
    Reverse [NOARG, BOXARG] "c-s" "Swap or reverse selection";
    OpenOutline [NOARG, TEXTARG, NULLEOW, BOXSTR] "c-o" "Open outline (list or Arg filename)";
    Save [NOARG, NULLARG_X3] "c-k d" "Save outline";
    Lost [NOARG] "a-h" "Bring back what a save took away";
    Exit [NOARG] "c-4" "Save changes and exit";
    ExitHint [NOARG] "esc" "Show the exit key";
    Abandon [NOARG] "c-k q" "Leave without saving";
    Tell [NOARG] "a-t" "Tell what a key does";
    Help [NOARG] "F1" "This list of keys";
    PreviousLine [NOARG, NULLARG, BOXARG, STREAMARG] "up" "Go to Previous Line";
    NextLine [NOARG, NULLARG, BOXARG, STREAMARG] "down" "Go to Next Line";
    StartOfNote [NOARG, NULLARG, BOXARG, STREAMARG] "c-pgup" "Go to Start of Note";
    EndOfNote [NOARG, NULLARG, BOXARG, STREAMARG] "c-pgdn" "Go to End of Note";
    NewLine [NOARG] "enter" "New Line";
    Tab [NOARG] "tab, c-i" "Tab, to under the line above";
    DeleteLine [NOARG] "c-y" "Delete Line";
    CloseNote [NOARG] "esc" "Close the note";
}

use Command::*;

impl Command {
    pub fn forms(self, view: View) -> Vec<Form> {
        // Only a note can extend a selection onto another line.
        if view == View::Outline
            && matches!(
                self,
                PreviousScreen | NextScreen | StartOfWindow | EndOfWindow
            )
        {
            return vec![Form::NoArg];
        }
        self.arguments()
            .iter()
            .map(|&(form, _)| form)
            .filter(|&form| view == View::Note || form != Form::StreamArg)
            .collect()
    }

    fn argument_name(self, form: Form) -> &'static str {
        self.arguments()
            .iter()
            .find_map(|&(f, name)| (f == form).then_some(name))
            .expect("the binding was checked against the command's arguments")
    }
}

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

const LINKS_NOTE: &str = "Hidden link: [label] URL shows [label].\nleft/right skip URL; typing adds space.\nbksp/del keep link; a-u unlinks.\na-e edits URL; a-v reveals.";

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
                    map.add(group, Save, &[Form::NullArg3], "F2", description);
                    if view == View::Note {
                        continue;
                    }
                    map.add(group, Save, &[Form::NoArg], keys, description);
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
            if forms.iter().any(|f| *f != Form::NoArg)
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
                    note: if row.group == "Links" { LINKS_NOTE } else { "" },
                });
            }
            let qualifier = if row.forms == [Form::NullArg3] {
                "Arg x3 ".to_owned()
            } else if row.forms.len() != row.command.forms(self.view).len()
                && row.forms != [Form::NoArg]
            {
                let forms = row
                    .forms
                    .iter()
                    .map(|&form| row.command.argument_name(form))
                    .collect::<Vec<_>>()
                    .join("+");
                format!("{forms} ")
            } else {
                String::new()
            };
            let labels = row
                .keys
                .iter()
                .map(|key| key.label())
                .collect::<Vec<_>>()
                .join(", ");
            let description = match (row.command, row.forms.as_slice()) {
                (DeleteChar, [Form::NoArg]) => "Delete Character",
                (DeleteChar, forms) if !forms.contains(&Form::NoArg) => "Delete selection",
                (Reverse, [Form::NoArg]) => "Swap adjacent characters",
                (Reverse, [Form::BoxArg]) => "Reverse selected text",
                (Save, [Form::NullArg3]) => "Save whole outline",
                _ => row.description,
            };
            self.help
                .last_mut()
                .unwrap()
                .commands
                .push((format!("{qualifier}{labels}"), description));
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
            _ if form != Form::NoArg => DatePolicy::Keep,
            Self::Run(
                Arg | LastText | ClipText | OpenTarget | OpenOutline | MoveUnderRoot | Reverse
                | Insert | Export | Import | Undo | Redo | ExitHint | Tell | DeleteHeadline,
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
        for form in [
            Form::NoArg,
            Form::TextArg,
            Form::NullArg,
            Form::BoxArg,
            Form::StreamArg,
            Form::NullArg3,
        ] {
            match self.resolve(view, form, first, key) {
                Input::Run(cmd) => {
                    let name = cmd.argument_name(form);
                    if let Some((_, forms)) = commands.iter_mut().find(|(c, _)| *c == cmd) {
                        forms.push(name);
                    } else {
                        commands.push((cmd, vec![name]));
                    }
                }
                Input::Prefix(_) => *pending = Some(key),
                Input::Type(c) => descriptions.push(match cp437_byte(c) {
                    Some(byte) => format!("type {:?} (NOARG)", screen_char(byte)),
                    None => "unsupported character (NOARG)".to_owned(),
                }),
                Input::Ignore => descriptions.push("ignored (NOARG)".to_owned()),
                _ => {}
            }
        }
        for (cmd, forms) in commands {
            descriptions.push(format!("{} ({})", cmd.name(), forms.join("+")));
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
                if form != Form::NoArg
                    && row
                        .forms
                        .iter()
                        .any(|f| !matches!(f, Form::NoArg | Form::NullArg3))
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
        if form != Form::NoArg && plain && key.base == Base::Esc {
            return Input::Cancel;
        }
        let result = self.lookup(view, form, chord, |_| true);
        if matches!(result, Input::Prefix(_) | Input::Run(_)) {
            return result;
        }
        // SKPlus compatibility defaults only. A custom binding in the
        // outline must never consume a keystroke in an open note.
        if form == Form::NoArg && view == View::Note && first.is_none() {
            if key == Key::new(Base::Char('k'), true, false, false) {
                return Input::Prefix(DatePolicy::Before);
            }
            if plain && key.base == Base::F(9) {
                return Input::Ignore;
            }
        }
        // Editing a literal takes precedence over selection commands, but
        // with an empty Arg these keys need a selection.
        if form == Form::NullArg
            && plain
            && matches!(key.base, Base::Keypad('+' | '-') | Base::Delete)
            && matches!(result, Input::Invalid(Copy | Cut | DeleteChar))
        {
            return result;
        }
        if plain && matches!(form, Form::NullArg | Form::TextArg) {
            return Input::Field;
        }
        if plain && form == Form::NoArg {
            if let Base::Char(c) | Base::Keypad(c) = key.base {
                return Input::Type(c);
            }
        }
        result
    }
}

const LINKS: Group = (
    "Links",
    &[OpenTarget, Unlink, EditLink, RevealLinks, Back, Forward],
);
const ARGUMENTS: Group = ("Arguments", &[Arg, LastText, ClipText]);
const OTL_CLIPBOARD: Group = ("OTL text ↔ session clipboard", &[Copy, Cut, Insert]);
const DESKTOP_CLIPBOARD: Group = ("Session clipboard ↔ desktop clipboard", &[Export, Import]);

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
    ("Inserting", &[Date, InsertHeadline, InsertHeadlineDeeper]),
    (
        "Deleting",
        &[
            DeletePreviousChar,
            DeleteChar,
            DeletePreviousWord,
            DeleteWord,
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
            MoveUnderRoot,
        ],
    ),
    ("Notes", &[Note, PreviousNote, NextNote]),
    LINKS,
    ARGUMENTS,
    (
        "Searching",
        &[FindForward, FindBackward, SearchReplace, SearchOptions],
    ),
    OTL_CLIPBOARD,
    DESKTOP_CLIPBOARD,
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
    ("Tags", &[MarkDone, Filters, FilterAgain]),
    (
        "File",
        &[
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
            DeletePreviousWord,
            DeleteWord,
            DeleteLine,
        ],
    ),
    ("Undo", &[Undo, Redo]),
    ARGUMENTS,
    (
        "Searching",
        &[FindForward, FindBackward, SearchReplace, SearchOptions],
    ),
    OTL_CLIPBOARD,
    DESKTOP_CLIPBOARD,
    ("Notes", &[CloseNote, PreviousNote, NextNote]),
    LINKS,
    (
        "Other commands",
        &[Reverse, OpenOutline, Save, Exit, Tell, Help],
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
        map.rebind(view, Reverse, &[Form::BoxArg], "c-esc").unwrap();
        let rows = |map: &Keymap| {
            map.help(view)
                .iter()
                .flat_map(|group| group.commands.clone())
                .collect::<Vec<_>>()
        };
        assert!(rows(map).contains(&("BOXARG c-esc".to_owned(), "Reverse selected text")));
        assert!(rows(map).contains(&("c-s".to_owned(), "Swap adjacent characters")));
        assert_eq!(
            map.resolve(view, Form::BoxArg, None, Key::parse("c-esc").unwrap()),
            Input::Run(Reverse)
        );
        assert_eq!(
            map.resolve(view, Form::BoxArg, None, Key::parse("esc").unwrap()),
            Input::Cancel
        );
        map.rebind(view, Reverse, &[Form::BoxArg], "c-s").unwrap();
        assert_eq!(map.help(view), DEFAULTS.help(view));
        map.rebind(view, Copy, &[Form::BoxArg], "F6").unwrap();
        assert!(map.label(view, Copy, Form::StreamArg).is_none());
        assert!(map.label(View::Note, Copy, Form::StreamArg).is_some());
        assert!(rows(map)
            .iter()
            .all(|(label, _)| !label.contains("STREAMARG")));
    }

    #[test]
    fn command_argument_names_share_the_same_input_for_assignment() {
        use Form::*;
        let mut map = Keymap::defaults();
        let map = Arc::make_mut(&mut map);
        let view = View::Outline;
        // One input can only select one command, even if the commands
        // would interpret it differently.
        assert!(map.rebind(view, ClipText, &[NullArg], "F3").is_err());
        assert!(map.rebind(view, Copy, &[BoxArg], "F3").is_err());
        map.rebind(view, FindForward, &[BoxArg], "F6").unwrap();
        assert_eq!(
            map.tell(view, &mut None, Key::parse("F6").unwrap()),
            "F6  FindForward (BOXSTR)"
        );
        assert_eq!(
            map.tell(view, &mut None, Key::parse("F3").unwrap()),
            "F3  FindForward (NOARG+TEXTARG+NULLEOW)"
        );
    }

    #[test]
    fn bad_assignments_preserve_the_previous_keys_and_help() {
        use Form::*;
        let mut map = Keymap::defaults();
        let map = Arc::make_mut(&mut map);
        let view = View::Outline;
        let help = map.help(view).to_vec();
        for (command, form, keys) in [
            (Exit, NoArg, "c-k"),
            (Exit, NoArg, "F3 x"),
            (Exit, NoArg, "c-k c-d"),
            (Exit, NoArg, "F6, c-k D"),
            (Exit, NoArg, "F6, f6"),
            (Exit, NoArg, "F6, F6 a"),
            (Exit, NoArg, "F6 x y"),
            (Exit, NoArg, "bad"),
            (Exit, TextArg, "F6"),
            (Cut, StreamArg, "F6"),
            (CloseNote, NoArg, "F6"),
            (Reverse, NullArg, "c-s"),
            (FindForward, NullArg, "esc"),
        ] {
            assert!(map.rebind(view, command, &[form], keys).is_err(), "{keys}");
            assert_eq!(map.help(view), help);
            assert_eq!(
                map.resolve(view, NoArg, None, Key::parse("c-4").unwrap()),
                Input::Run(Exit)
            );
        }
    }
}
