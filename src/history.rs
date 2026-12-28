//! The changes made to a list while otled runs, for an undo that SKPlus
//! does not have: `a-bksp` takes the latest change back and `as-bksp` puts it
//! back. The items are the bytes of a note or the headlines of an outline. No
//! command knows of it: whoever owns the lines says what they were before a
//! key and what they are after it, and the stretch that differs is kept.

/// An item in the history of a note or outline.
pub(crate) trait Kept: Clone + PartialEq {
    /// Equal bytes are interchangeable. Equal headlines can carry distinct
    /// marks, jump targets and note histories.
    const INTERCHANGEABLE: bool = false;

    /// Whether this is the line that a change left in its place. A headline
    /// is, whatever is open or marked by now.
    fn is(&self, left: &Self) -> bool {
        self == left
    }

    /// A move keeps the live line, including later marks and private history.
    /// Only outlines have levels or folds to restore after reordering.
    fn restore_position(&mut self, _before: &Self, _after: &Self) {}
}

impl Kept for u8 {
    const INTERCHANGEABLE: bool = true;
}
#[cfg(test)]
impl Kept for Vec<u8> {}

/// An in-place edit preserves the identity and order of all lines. Equal
/// lengths alone cannot tell us this, since a move can swap two lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edit {
    Splice,
    InPlace,
    /// The same contiguous lines, starting at a different index or level.
    Move {
        from: usize,
        to: usize,
        count: usize,
    },
}

impl Edit {
    /// How much of each end can be unchanged. A move of identical
    /// headlines is still a move for both history and hoists.
    pub(crate) fn limits(self, len: usize) -> (usize, usize) {
        match self {
            Self::Move { from, to, count } => (from.min(to), len - from.max(to) - count),
            _ => (len, len),
        }
    }

    pub(crate) fn reversed(self) -> Edit {
        match self {
            Self::Move { from, to, count } => Self::Move {
                from: to,
                to: from,
                count,
            },
            _ => self,
        }
    }

    pub(crate) fn reorder<T>(self, lines: &mut [T]) {
        if let Self::Move { from, to, count } = self {
            if from < to {
                lines[from..to + count].rotate_left(count);
            } else if from > to {
                lines[to..from + count].rotate_right(count);
            }
        }
    }

    /// Follow an original line through a move, even when several look alike.
    pub(crate) fn moved(self, i: usize) -> usize {
        let Self::Move { from, to, count } = self else {
            return i;
        };
        if (from..from + count).contains(&i) {
            return to + (i - from);
        }
        let without = if i >= from + count { i - count } else { i };
        if without >= to {
            without + count
        } else {
            without
        }
    }
}

/// One change: the lines it found, the lines it left in their place, and the
/// cursor's place before and after (a line and a column).
#[derive(Debug, Clone)]
struct Change<T> {
    edit: Edit,
    /// Identity of the latest move in this revision, including across
    /// intervening typing, undos and new branches of history.
    last_move: usize,
    /// The first line that changed.
    at: usize,
    before: Vec<T>,
    after: Vec<T>,
    from: (usize, usize),
    to: (usize, usize),
}

/// What taking a change back, or putting it back, did to the lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Put {
    pub edit: Edit,
    /// The first line that gave way.
    pub at: usize,
    /// How many lines gave way, and how many came in their place.
    pub gone: usize,
    pub came: usize,
    /// Where the cursor goes.
    pub cursor: (usize, usize),
}

// Snapshots of note histories share immutable tails. Copying an entire
// stack per visit makes even a fixed-size note take quadratic space.
use std::sync::Arc;

#[derive(Clone)]
struct Stack<T> {
    top: Option<Arc<Entry<T>>>,
    len: usize,
}
#[derive(Clone)]
struct Entry<T> {
    value: T,
    next: Option<Arc<Entry<T>>>,
}

impl<T> std::fmt::Debug for Stack<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stack").field("len", &self.len).finish()
    }
}
impl<T> Drop for Stack<T> {
    fn drop(&mut self) {
        // Release long histories without recursing.
        while let Some(entry) = self.top.take().and_then(Arc::into_inner) {
            self.top = entry.next;
        }
    }
}
impl<T> Stack<T> {
    fn new() -> Self {
        Self { top: None, len: 0 }
    }
    fn last(&self) -> Option<&T> {
        self.top.as_ref().map(|v| &v.value)
    }
    fn push(&mut self, value: T) {
        self.top = Some(Arc::new(Entry {
            value,
            next: self.top.take(),
        }));
        self.len += 1;
    }
    fn pop(&mut self) -> Option<T>
    where
        T: Clone,
    {
        let entry = Arc::unwrap_or_clone(self.top.take()?);
        self.top = entry.next;
        self.len -= 1;
        Some(entry.value)
    }
}

/// The changes made to one list of lines, the latest last, and those taken back
/// since the latest: what `a-bksp` takes back and `as-bksp` puts back.
#[derive(Debug, Clone)]
pub(crate) struct History<T> {
    done: Stack<Change<T>>,
    move_serial: usize,
    undone: Stack<Change<T>>,
    /// Set while one typed character follows another, to how many changes there
    /// were when the first was typed: all of them make one change, the one
    /// after those.
    typing: Option<usize>,
    /// What `typing` was before the key that is being taken.
    was_typing: Option<usize>,
}

impl<T> Default for History<T> {
    fn default() -> History<T> {
        History {
            done: Stack::new(),
            move_serial: 0,
            undone: Stack::new(),
            typing: None,
            was_typing: None,
        }
    }
}

/// Two notes, or two headlines, are the same whatever changes led to them.
impl<T> PartialEq for History<T> {
    fn eq(&self, _: &History<T>) -> bool {
        true
    }
}

impl<T: Kept> History<T> {
    pub(crate) fn last_move(&self) -> usize {
        self.done.last().map_or(0, |change| change.last_move)
    }

    /// A key is taken, or a paste: it ends the typing that was going on, unless
    /// it types a character itself (`typed`).
    pub(crate) fn key(&mut self) {
        self.was_typing = self.typing.take();
    }

    /// The key types a character: with those typed right before it, it makes
    /// one change.
    pub(crate) fn typed(&mut self) {
        self.typing = self.was_typing.take().or(Some(self.done.len));
    }

    /// A change is made: `old` were the lines and `from` the cursor's place
    /// before it, `new` and `to` after. It joins the typing that is going on, if
    /// any, and nothing is left to put back: unless it is the very change that
    /// was to be put back next, made by hand. Then the lines are what putting
    /// it back would have left, and the changes after it can still be put
    /// back, which is what the answer says.
    pub(crate) fn record(
        &mut self,
        old: Vec<T>,
        from: (usize, usize),
        new: &[T],
        to: (usize, usize),
    ) -> bool {
        self.record_edit(Edit::Splice, old, from, new, to)
    }

    pub(crate) fn record_edit(
        &mut self,
        edit: Edit,
        mut old: Vec<T>,
        mut from: (usize, usize),
        new: &[T],
        to: (usize, usize),
    ) -> bool {
        debug_assert!(edit != Edit::InPlace || old.len() == new.len());
        if self.typing.is_some_and(|start| self.done.len > start) {
            // Back to the lines as they were before the first typed character.
            let typed = self.done.pop().expect("there is a change");
            old.splice(typed.at..typed.at + typed.after.len(), typed.before);
            from = typed.from;
        }
        // Equality ignores a note's private undo history. Keep the whole
        // permutation even when equal headlines would trim away its ends.
        let (prefix, suffix) = edit.limits(old.len());
        let at = old
            .iter()
            .zip(new)
            .take(prefix)
            .take_while(|(a, b)| a == b)
            .count();
        let same_end = old[at..]
            .iter()
            .rev()
            .zip(new[at..].iter().rev())
            .take(suffix)
            .take_while(|(a, b)| a == b)
            .count();
        old.truncate(old.len() - same_end);
        let change = Change {
            last_move: self.last_move(),
            edit,
            at,
            before: old.split_off(at),
            after: new[at..new.len() - same_end].to_vec(),
            from,
            to,
        };
        self.push_change(change, 0, new)
    }

    /// Record a known range without copying the rest of the note.
    pub(crate) fn replace(
        &mut self,
        line: &mut Vec<T>,
        offset: usize,
        range: std::ops::Range<usize>,
        with: &[T],
        from: (usize, usize),
        to: (usize, usize),
    ) -> bool {
        self.key();
        if &line[range.clone()] == with {
            return false;
        }
        let change = Change {
            last_move: self.last_move(),
            edit: Edit::Splice,
            at: offset + range.start,
            before: line.splice(range, with.iter().cloned()).collect(),
            after: with.to_vec(),
            from,
            to,
        };
        self.push_change(change, offset, line);
        true
    }

    fn push_change(&mut self, mut change: Change<T>, offset: usize, new: &[T]) -> bool {
        let edit = change.edit;
        let again = self.undone.last().is_some_and(|next| {
            // Typing can recreate an in-place replacement. A move also
            // carries the identities of its lines, even when they look alike.
            let moving =
                matches!(edit, Edit::Move { .. }) || matches!(next.edit, Edit::Move { .. });
            (!moving || next.edit == edit) && change.same_effect(next, offset, new)
        });
        if again {
            change.last_move = self.undone.pop().unwrap().last_move;
        } else {
            self.undone = Stack::new();
            if matches!(edit, Edit::Move { .. }) {
                self.move_serial += 1;
                change.last_move = self.move_serial;
            }
        }
        self.done.push(change);
        again
    }

    /// How many changes are made and not taken back.
    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.done.len
    }

    /// Whether a change is taken back that can be put back.
    #[cfg(test)]
    pub(crate) fn has_undone(&self) -> bool {
        self.undone.len != 0
    }

    /// Take back the latest change: the lines it left give way to those it
    /// found. `None` if there is no change to take back.
    pub(crate) fn take_back(&mut self, lines: &mut Vec<T>) -> Option<Put> {
        let change = self.done.pop()?;
        let put = change.put(
            lines,
            change.edit.reversed(),
            &change.after,
            &change.before,
            change.from,
        );
        match put {
            Some(_) => self.undone.push(change),
            None => *self = History::default(),
        }
        put
    }

    /// Make again the change that was taken back last. `None` if there is none.
    pub(crate) fn put_back(&mut self, lines: &mut Vec<T>) -> Option<Put> {
        let change = self.undone.pop()?;
        let put = change.put(lines, change.edit, &change.before, &change.after, change.to);
        match put {
            Some(_) => self.done.push(change),
            None => *self = History::default(),
        }
        put
    }

    /// The changes are these lines': the latest left the lines that are there,
    /// and so did taking back the one that can be put back.
    #[cfg(test)]
    pub(crate) fn fits(&self, lines: &[T]) -> bool {
        let has = |at: usize, left: &[T]| are_there(lines, at, left);
        let (done, undone) = (self.done.last(), self.undone.last());
        done.is_none_or(|c| has(c.at, &c.after)) && undone.is_none_or(|c| has(c.at, &c.before))
    }
}

/// Whether the lines from line `at` on are those that a change left.
fn are_there<T: Kept>(lines: &[T], at: usize, left: &[T]) -> bool {
    lines
        .get(at..at + left.len())
        .is_some_and(|now| now.iter().zip(left).all(|(now, left)| now.is(left)))
}

impl<T: Kept> Change<T> {
    /// Two splices can produce the same bytes at different offsets (delete
    /// either of two identical letters). Compare their inverses over just
    /// the affected span. The history guarantees the same starting state.
    fn same_effect<'a>(&'a self, other: &'a Self, offset: usize, new: &'a [T]) -> bool {
        if !T::INTERCHANGEABLE && (self.at != other.at || self.after.len() != other.after.len()) {
            return false;
        }
        let start = self.at.min(other.at);
        let end = (self.at + self.after.len()).max(other.at + other.after.len());
        if start < offset
            || end > offset + new.len()
            || !are_there(new, other.at - offset, &other.after)
        {
            return false;
        }
        let before = |change: &'a Self| {
            new[start - offset..change.at - offset]
                .iter()
                .chain(&change.before)
                .chain(&new[change.at - offset + change.after.len()..end - offset])
        };
        self.before.len() + other.after.len() == other.before.len() + self.after.len()
            && before(self)
                .zip(before(other))
                .all(|(left, right)| left.is(right))
    }

    /// Replace the expected lines with their saved values. A mismatch
    /// invalidates the history and leaves the lines untouched.
    fn put(
        &self,
        lines: &mut Vec<T>,
        edit: Edit,
        there: &[T],
        back: &[T],
        cursor: (usize, usize),
    ) -> Option<Put> {
        let at = self.at;
        if !are_there(lines, at, there) {
            return None;
        }
        if matches!(edit, Edit::Move { .. }) {
            edit.reorder(lines);
            for (offset, old) in there.iter().enumerate() {
                let dest = edit.moved(at + offset);
                lines[dest].restore_position(old, &back[dest - at]);
            }
        } else if edit == Edit::InPlace {
            // A batch may span unrelated lines between matches. Preserve their
            // current state, including marks, folds and private undo histories.
            for (line, saved) in lines[at..].iter_mut().zip(back) {
                if !line.is(saved) {
                    line.clone_from(saved);
                }
            }
        } else {
            lines.splice(at..at + there.len(), back.iter().cloned());
        }
        Some(Put {
            edit,
            at,
            gone: there.len(),
            came: back.len(),
            cursor,
        })
    }
}

#[test]
fn snapshots_share_tails_and_undo_branches_are_independent() {
    let mut stack = Stack::new();
    for n in 0..100_000 {
        stack.push(n);
    }
    let mut branch = stack.clone();
    assert_eq!(branch.pop(), Some(99_999));
    branch.push(0);
    assert_eq!(stack.last(), Some(&99_999));
    assert_eq!(branch.last(), Some(&0));
    assert!(Arc::ptr_eq(
        stack.top.as_ref().unwrap().next.as_ref().unwrap(),
        branch.top.as_ref().unwrap().next.as_ref().unwrap()
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<Vec<u8>> {
        text.split(' ')
            .map(|line| line.as_bytes().to_vec())
            .collect()
    }

    /// A change keeps the stretch that differs and no more, and comes back and
    /// goes again with the cursor's place.
    #[test]
    fn a_change_is_taken_back_and_put_back() {
        let mut history = History::default();
        let mut now = lines("a b c d");
        let was = now.clone();
        now.splice(1..3, lines("x y z"));
        history.record(was.clone(), (1, 0), &now, (3, 1));
        assert_eq!(history.count(), 1);
        assert!(history.fits(&now));

        let put = history.take_back(&mut now).expect("a change to take back");
        assert_eq!((put.at, put.gone, put.came, put.cursor), (1, 3, 2, (1, 0)));
        assert_eq!(now, was);
        assert!(history.has_undone() && history.count() == 0);
        assert_eq!(history.take_back(&mut now), None);

        let put = history.put_back(&mut now).expect("a change to put back");
        assert_eq!((put.at, put.gone, put.came, put.cursor), (1, 2, 3, (3, 1)));
        assert_eq!(now, lines("a x y z d"));
        assert_eq!(history.put_back(&mut now), None);
    }

    /// Characters typed one after another are one change; another key between
    /// them makes two.
    #[test]
    fn typing_is_one_change() {
        let mut history = History::default();
        let mut now = lines("a b");
        for (typed, key_between) in [("ax b", false), ("axy b", false), ("axyz b", true)] {
            if key_between {
                history.key();
            }
            history.key();
            history.typed();
            let was = std::mem::replace(&mut now, lines(typed));
            history.record(was, (0, typed.len() - 3), &now, (0, typed.len() - 2));
        }
        assert_eq!(history.count(), 2);
        let put = history.take_back(&mut now).unwrap();
        assert_eq!((now.clone(), put.cursor), (lines("axy b"), (0, 3)));
        let put = history.take_back(&mut now).unwrap();
        assert_eq!((now.clone(), put.cursor), (lines("a b"), (0, 1)));
    }

    /// A new change leaves nothing to put back, and lines that are not those a
    /// change left are not touched: the changes are forgotten.
    /// The change that was taken back last, made by hand, leaves what was
    /// taken back before it to be put back; any other change leaves nothing.
    #[test]
    fn a_change_made_again_by_hand_leaves_the_rest_to_put_back() {
        let mut history = History::default();
        let mut now = lines("a");
        for text in ["a b", "a b c"] {
            let was = std::mem::replace(&mut now, lines(text));
            assert!(!history.record(was, (0, 0), &now, (1, 0)));
        }
        history.take_back(&mut now).unwrap();
        history.take_back(&mut now).unwrap();
        assert_eq!(now, lines("a"));
        let was = std::mem::replace(&mut now, lines("a b"));
        assert!(history.record(was, (0, 0), &now, (1, 0)));
        assert_eq!((history.count(), history.has_undone()), (1, true));
        history.put_back(&mut now).unwrap();
        assert_eq!(now, lines("a b c"));
        assert!(history.fits(&now));
        // Another line in its place is another change.
        history.take_back(&mut now).unwrap();
        let was = std::mem::replace(&mut now, lines("a b d"));
        assert!(!history.record(was, (0, 0), &now, (1, 0)));
        assert!(!history.has_undone());
    }

    #[test]
    fn what_cannot_be_put_back() {
        let mut history = History::default();
        let mut now = lines("a b");
        history.record(lines("a"), (0, 0), &now, (1, 0));
        history.take_back(&mut now).unwrap();
        let was = std::mem::replace(&mut now, lines("a c"));
        history.record(was, (0, 0), &now, (1, 0));
        assert!(!history.has_undone());

        let mut other = lines("a d");
        assert!(!history.fits(&other));
        assert_eq!(history.take_back(&mut other), None);
        assert_eq!(other, lines("a d"));
        assert_eq!(history.count(), 0);
    }
}
