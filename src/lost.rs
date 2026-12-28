//! What the saves of an outline took away: the headlines that are in one
//! version and not in the next, each with those below it that went with it,
//! and the notes that lost lines. `otled` lists them (`a-h`) and brings one
//! back (`Editor::bring_back`). It stands on `compare`: a headline whose text
//! was changed, or that moved, is not lost.

use crate::compare::{compare, note_lines, Kind, NoteLine};
use crate::note;
use crate::outline::Headline;
use crate::search;
use crate::versions::{adjacent, Version};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug)]
struct Sibling {
    text: Vec<u8>,
    previous: Option<usize>,
}

/// The immediate parent and preceding sibling at each position. Recovery
/// uses the same relationships in the old, saved and current outlines.
pub(crate) fn relatives(
    lines: &[Headline],
) -> impl Iterator<Item = (Option<usize>, Option<usize>)> + '_ {
    let mut ancestors: Vec<usize> = Vec::new();
    lines.iter().enumerate().map(move |(i, h)| {
        let mut previous = None;
        while let Some(&j) = ancestors.last() {
            if lines[j].level < h.level {
                break;
            }
            if lines[j].level == h.level {
                previous = Some(j);
            }
            ancestors.pop();
        }
        let parent = ancestors.last().copied();
        ancestors.push(i);
        (parent, previous)
    })
}

/// A headline that lost part of its note can have moved or been
/// renamed at the same time. Keep its location after that save.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Survivor {
    pub at: usize,
    pub title: Vec<u8>,
    pub under: Option<(usize, Arc<[u8]>)>,
}

/// The earlier siblings to try when restoring one row. All rows from a save
/// share one index, with one text and one link per old headline.
#[derive(Clone, Debug)]
pub struct Earlier {
    index: Arc<[Sibling]>,
    start: Option<usize>,
    pub(crate) parent: Option<usize>,
    pub(crate) survivor: Option<Survivor>,
}

impl Earlier {
    pub(crate) fn indexed(&self) -> impl Iterator<Item = (usize, &Vec<u8>)> {
        std::iter::successors(self.start, |&i| self.index[i].previous)
            .map(|i| (i, &self.index[i].text))
    }

    pub fn iter(&self) -> impl Iterator<Item = &Vec<u8>> {
        self.indexed().map(|(_, text)| text)
    }

    pub fn is_empty(&self) -> bool {
        self.start.is_none()
    }
}

impl PartialEq for Earlier {
    fn eq(&self, other: &Self) -> bool {
        self.parent == other.parent
            && self.survivor == other.survivor
            && self.indexed().eq(other.indexed())
    }
}

/// A headline that a save took away, with all that went with it; or one that
/// is still there, as it was before a save took lines of its note away.
#[derive(Clone, Debug, PartialEq)]
pub struct Lost {
    /// The version that the save wrote, by its name in the list of versions:
    /// that is when the save was.
    pub when: String,
    /// The headline as it was, and after it those below it that went with
    /// it, at their levels in the old version.
    pub lines: Vec<Headline>,
    /// The headline is still in the outline: the save took lines of its note.
    pub note_only: bool,
    /// The text of the headline it was under; none at the top level.
    pub under: Option<Arc<[u8]>>,
    /// The texts of the headlines that were before it under the same
    /// headline, the nearest first. (For a note that lost lines, the nearest
    /// is its own headline.)
    pub after: Earlier,
}

impl Lost {
    /// How many headlines below it went with it.
    pub fn below(&self) -> usize {
        self.lines.len() - 1
    }

    /// How many of its headlines have a note.
    pub fn notes(&self) -> usize {
        let noted = |h: &&Headline| h.note.as_ref().is_some_and(|note| !note.is_empty());
        self.lines.iter().filter(noted).count()
    }

    /// One of its headlines has the text, in what it says or (with the Search
    /// Option *Include Notes*) in a line of its note, as a search with these options
    /// finds it.
    pub fn has(&self, text: &[u8], options: &search::Options) -> bool {
        let found = |all: &[u8]| search::find(all, text, 0, options).is_some();
        self.lines.iter().any(|h| {
            let note = h.note.as_deref().filter(|_| options.notes);
            found(&h.text) || note.is_some_and(|note| note::lines_of(note).into_iter().any(found))
        })
    }
}

/// What the save that made `new` of `old` took away, in the outline's order.
/// `when` names the save.
pub fn taken_away(old: &[Headline], new: &[Headline], when: &str) -> Vec<Lost> {
    let mut gone = vec![false; old.len()];
    let mut note_lost = vec![None; old.len()];
    for step in compare(old, new) {
        match (step.kind, step.old, step.new) {
            (Kind::Gone, Some(o), _) => gone[o] = true,
            (Kind::Changed { note: true, .. }, Some(o), Some(n)) => {
                let lines = note_lines(old[o].note_bytes(), new[n].note_bytes());
                if lines.iter().any(|line| matches!(line, NoteLine::Gone(_))) {
                    note_lost[o] = Some(n);
                }
            }
            _ => {}
        }
    }
    if !gone.contains(&true) && note_lost.iter().all(Option::is_none) {
        return Vec::new();
    }
    let (parents, index): (Vec<_>, Vec<_>) = relatives(old)
        .zip(old)
        .map(|((parent, previous), h)| {
            (
                parent,
                Sibling {
                    text: h.text.clone(),
                    previous,
                },
            )
        })
        .unzip();
    let now: Vec<_> = relatives(new).map(|(parent, _)| parent).collect();
    let index: Arc<[Sibling]> = index.into();
    // One long parent can appear in every row, both before and after
    // the save. Share its bytes across those rows, including note losses.
    let mut titles = HashMap::<&[u8], Arc<[u8]>>::new();
    // Index both versions end to end. Hash a parent's full title once,
    // regardless of how many siblings share it.
    let mut by_parent = HashMap::new();
    let mut shared =
        |at: usize, text| {
            Arc::clone(by_parent.entry(at).or_insert_with(|| {
                Arc::clone(titles.entry(text).or_insert_with(|| Arc::from(text)))
            }))
        };
    let mut lost = |i: usize| {
        let survivor = note_lost[i].map(|n| Survivor {
            at: n,
            title: new[n].text.clone(),
            under: now[n].map(|p| (p, shared(old.len() + p, new[p].text.as_slice()))),
        });
        let note_only = survivor.is_some();
        let mut line = old[i].clone();
        line.marked = false;
        Lost {
            when: when.to_string(),
            lines: vec![line],
            note_only,
            under: parents[i].map(|p| shared(p, old[p].text.as_slice())),
            after: Earlier {
                index: index.clone(),
                parent: parents[i],
                survivor,
                start: if note_only {
                    Some(i)
                } else {
                    index[i].previous
                },
            },
        }
    };
    // A headline that is gone goes with the one it was under, if that is gone.
    let mut all: Vec<Lost> = Vec::new();
    let mut with: Vec<Option<usize>> = vec![None; old.len()];
    for i in 0..old.len() {
        if gone[i] {
            match parents[i].and_then(|p| with[p]) {
                Some(row) => {
                    let mut line = old[i].clone();
                    line.marked = false;
                    all[row].lines.push(line);
                    with[i] = Some(row);
                }
                None => {
                    with[i] = Some(all.len());
                    all.push(lost(i));
                }
            }
        } else if note_lost[i].is_some() {
            all.push(lost(i));
        }
    }
    all
}

/// Start with the latest save, preserving the outline order within it.
fn newest_first(saves: impl DoubleEndedIterator<Item = Vec<Lost>>) -> Vec<Lost> {
    saves.rev().flatten().collect()
}

/// What the saves took away from an in-memory series, oldest version first.
pub fn all(versions: &[(String, Vec<Headline>)]) -> Vec<Lost> {
    newest_first(
        versions
            .windows(2)
            .map(|save| taken_away(&save[0].1, &save[1].1, &save[1].0)),
    )
}

/// Stream versions from disk, keeping the losses and a count of unreadable
/// snapshots. As in the CLI, a gap does not discard the last readable one.
pub fn from_versions(versions: &[Version]) -> (Vec<Lost>, usize) {
    let mut saves = Vec::new();
    let mut skipped = 0;
    for (version, result) in adjacent(versions) {
        match result {
            Err(_) => skipped += 1,
            Ok(pair) => {
                if let Some(old) = pair.older {
                    saves.push(taken_away(&old.lines, &pair.newer.lines, &version.name));
                }
            }
        }
    }
    (newest_first(saves.into_iter()), skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outline::Editor;

    fn outline(lines: &[(usize, &str, &str)]) -> Vec<Headline> {
        let first = Editor::new().headlines()[0].clone();
        let line = |&(level, text, note): &(usize, &str, &str)| {
            let mut h = first.clone();
            h.level = level;
            h.text = text.as_bytes().to_vec();
            h.note = (!note.is_empty()).then(|| note.as_bytes().to_vec());
            h
        };
        lines.iter().map(line).collect()
    }

    fn texts(lost: &Lost) -> Vec<String> {
        let text = |h: &Headline| {
            format!(
                "{}{}",
                "  ".repeat(h.level),
                String::from_utf8_lossy(&h.text)
            )
        };
        lost.lines.iter().map(text).collect()
    }

    fn strings(texts: &Earlier) -> Vec<String> {
        let text = |t: &Vec<u8>| String::from_utf8_lossy(t).into_owned();
        texts.iter().map(text).collect()
    }

    #[test]
    fn restoring_many_deleted_siblings_shares_their_original_order() {
        let old = vec![outline(&[(0, "sibling", "")]).remove(0); 2048];
        let rows = taken_away(&old, &[], "today");
        assert_eq!(rows.len(), old.len());
        let last = &rows.last().unwrap().after;
        assert_eq!(last.index.len(), old.len());
        assert!(rows[0].after.is_empty());
        assert!(Arc::ptr_eq(&rows[0].after.index, &last.index));
        assert_eq!(last.iter().count(), old.len() - 1);
    }

    #[test]
    fn losses_under_a_long_parent_share_its_title_across_both_versions() {
        let long = "x".repeat(32_768);
        let old = outline(&[
            (0, &long, ""),
            (1, "A", "note"),
            (1, "B", "note"),
            (1, "C", ""),
        ]);
        let new = outline(&[(0, &long, ""), (1, "A", ""), (1, "B", "")]);
        let lost = taken_away(&old, &new, "today");
        assert_eq!(lost.len(), 3);
        let title = lost[2].under.as_ref().unwrap();
        for row in &lost[..2] {
            let saved = row.after.survivor.as_ref().unwrap();
            assert!(Arc::ptr_eq(title, row.under.as_ref().unwrap()));
            assert!(Arc::ptr_eq(title, &saved.under.as_ref().unwrap().1));
        }
    }

    #[test]
    fn what_a_save_took_away() {
        let old = outline(&[
            (0, "Plans", ""),
            (1, "this week", ""),
            (1, "old ideas", "a note"),
            (2, "one", ""),
            (3, "one a", "noted too"),
            (2, "two", ""),
            (1, "next year", ""),
            (0, "Today", "one\r\ntwo\r\nthree"),
            (1, "call the bank", ""),
            (0, "Reworded soon", ""),
            (0, "Moved", ""),
            (0, "End", "grows"),
        ]);
        let new = outline(&[
            (0, "Moved", ""),
            (0, "Plans", ""),
            (1, "this week", ""),
            (1, "next year", ""),
            (0, "Today", "one\r\nthree"),
            (0, "Reworded now", ""),
            (0, "End", "grows\r\nby a line"),
        ]);
        let lost = taken_away(&old, &new, "20261205_140200");
        assert_eq!(lost.len(), 3);
        // A headline with all below it is one.
        assert_eq!(
            texts(&lost[0]),
            ["  old ideas", "    one", "      one a", "    two"]
        );
        assert_eq!((lost[0].below(), lost[0].notes()), (3, 2));
        assert_eq!(lost[0].under.as_deref(), Some(&b"Plans"[..]));
        assert_eq!(strings(&lost[0].after), ["this week"]);
        assert_eq!(lost[0].when, "20261205_140200");
        assert!(!lost[0].note_only);
        // A note that lost a line: the headline as it was, to go after itself.
        assert_eq!(texts(&lost[1]), ["Today"]);
        assert!(lost[1].note_only);
        assert_eq!(
            lost[1].lines[0].note.as_deref(),
            Some(&b"one\r\ntwo\r\nthree"[..])
        );
        assert_eq!(
            (lost[1].under.as_deref(), strings(&lost[1].after)),
            (None, vec!["Today".to_string(), "Plans".to_string()])
        );
        // Under a headline that is still there.
        assert_eq!(texts(&lost[2]), ["  call the bank"]);
        assert_eq!(lost[2].under.as_deref(), Some(&b"Today"[..]));
        assert!(lost[2].after.is_empty());
        // No row for the reworded headline, the moved one, or the note that grew.
        // What it finds: a headline's text or its note, as a search does.
        let options = search::Options::default();
        assert!(lost[0].has(b"ONE A", &options));
        assert!(lost[0].has(b"noted", &options));
        assert!(!lost[0].has(b"bank", &options));
        // Nothing is lost from a version to itself, or by adding.
        assert!(taken_away(&old, &old, "x").is_empty());
        assert!(taken_away(&new[..2], &new, "x").is_empty());
    }

    #[test]
    fn a_headline_that_stays_keeps_what_is_under_it_out_of_the_row() {
        // SKPlus's Delete Headline takes the headline and leaves those under
        // it, a level up; one of them is deleted too.
        let old = outline(&[
            (0, "A", ""),
            (1, "B", ""),
            (2, "C", ""),
            (1, "D", ""),
            (0, "Z", ""),
        ]);
        let new = outline(&[(0, "B", ""), (1, "C", ""), (0, "Z", "")]);
        let lost = taken_away(&old, &new, "x");
        assert_eq!(lost.len(), 1);
        assert_eq!(texts(&lost[0]), ["A", "  D"]);
        assert_eq!(
            (lost[0].under.as_deref(), lost[0].after.iter().count()),
            (None, 0)
        );
        // Under a headline that stays, a headline that is gone is a row of its own.
        let new = outline(&[(0, "A", ""), (1, "B", ""), (1, "D", ""), (0, "Z", "")]);
        let lost = taken_away(&old, &new, "x");
        assert_eq!(lost.len(), 1);
        assert_eq!(texts(&lost[0]), ["    C"]);
        assert_eq!(lost[0].under.as_deref(), Some(&b"B"[..]));
    }

    #[test]
    fn the_newest_save_comes_first() {
        let one = outline(&[(0, "A", ""), (0, "B", ""), (0, "C", "")]);
        let two = outline(&[(0, "A", ""), (0, "C", "")]);
        let three = outline(&[(0, "C", ""), (0, "D", "")]);
        let versions = [
            ("first".to_string(), one),
            ("second".to_string(), two),
            ("third".to_string(), three),
        ];
        let lost = all(&versions);
        let rows: Vec<(String, Vec<String>)> =
            lost.iter().map(|l| (l.when.clone(), texts(l))).collect();
        assert_eq!(
            rows,
            [
                ("third".to_string(), vec!["A".to_string()]),
                ("second".to_string(), vec!["B".to_string()]),
            ]
        );
        assert!(all(&versions[..1]).is_empty());
        assert!(all(&[]).is_empty());
    }
}
