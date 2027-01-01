//! What differs between two versions of an outline: which headlines the later
//! one has added, taken away, moved or changed.
//!
//! The file gives a headline no name that lasts, so the two versions can be
//! matched only by what their headlines say. The headlines of both, in order,
//! are lined up by their text, the way `diff` lines up the lines of two files
//! (`align`). What does not line up is looked at again: gone in one place and
//! new in another with the same text and note is a headline that moved; gone
//! and new in the same place with texts much alike is one whose text changed.
//! The rest is gone, or new. A headline that lines up may still have another
//! level, or another note.
//!
//! Where the cursor is, what is open or closed and what is marked are left
//! out: they are how the outline was last looked at, not what it holds.

use crate::outline::Headline;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;

/// What became of a headline from the old version to the new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// In both, with the same text, level and note.
    Same,
    /// In both at the same place, but not the same in what is `true`.
    Changed { text: bool, level: bool, note: bool },
    /// Only in the old version.
    Gone,
    /// Only in the new version.
    New,
    /// Its place in the old version; the new one has it elsewhere (`new`).
    MovedAway,
    /// Its place in the new version; the old one had it elsewhere (`old`).
    MovedHere,
}

/// One line of the two versions seen as one outline: a headline of the old
/// version, of the new one, or of both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub kind: Kind,
    /// The headline in the old version, if it has it.
    pub old: Option<usize>,
    /// The headline in the new version, if it has it.
    pub new: Option<usize>,
}

/// A place with more headlines than this on each side that line up with
/// nothing is not searched for changed texts: two versions with so little in
/// common are not two states of one outline, and the search would take long.
const MOST_TO_PAIR: usize = 40_000;

// Limit the expensive part of comparing long titles across all gaps to
// the work of one pair at the field limit. Cheap bounds still apply.
const LONG_TITLE_CELLS: u64 = (crate::format::MAX_FIELD_BYTES as u64).pow(2);

/// The two versions as one outline, in order: each headline of the old one
/// and each of the new one is in exactly one step that is its place.
pub fn compare(old: &[Headline], new: &[Headline]) -> Vec<Step> {
    let mut repeated = HashSet::new();
    for version in [old, new] {
        let mut seen = HashSet::new();
        for h in version {
            if !seen.insert(h.text.as_slice()) {
                repeated.insert(h.text.as_slice());
            }
        }
    }
    let [a, b] = [old, new].map(|lines| {
        lines
            .iter()
            .map(|h| {
                let title = h.text.as_slice();
                (
                    title,
                    repeated.contains(title).then(|| (h.note_bytes(), h.level)),
                )
            })
            .collect::<Vec<_>>()
    });
    let mut pairs = align(&a, &b);
    let mut moved_to = vec![None; old.len()];
    let mut moved_from = vec![None; new.len()];
    // Reserve exact moves before allowing a surviving duplicate to match a
    // different note or level. Relax each distinction first within a gap.
    if !repeated.is_empty() {
        find_moves(old, new, &pairs, &mut moved_to, &mut moved_from, true);
        pairs = refine(&pairs, old, new, &moved_to, &moved_from, |h| {
            (&h.text, h.note_bytes())
        });
    }
    find_moves(old, new, &pairs, &mut moved_to, &mut moved_from, false);
    if !repeated.is_empty() {
        pairs = refine(&pairs, old, new, &moved_to, &moved_from, |h| &h.text);
    }

    let mut cells = LONG_TITLE_CELLS;
    let mut steps = Vec::with_capacity(old.len().max(new.len()));
    let (mut i, mut j) = (0, 0);
    let end = (old.len(), new.len());
    for &(pi, pj) in pairs.iter().chain(std::iter::once(&end)) {
        // What is between two headlines that line up.
        let pair = (pi - i).saturating_mul(pj - j) <= MOST_TO_PAIR;
        let arrival = |n: usize| {
            let from = moved_from[n];
            let kind = if from.is_some() {
                Kind::MovedHere
            } else {
                Kind::New
            };
            step(kind, from, Some(n))
        };
        for o in i..pi {
            if moved_to[o].is_some() {
                steps.push(step(Kind::MovedAway, Some(o), moved_to[o]));
                continue;
            }
            while j < pj && moved_from[j].is_some() {
                steps.push(arrival(j));
                j += 1;
            }
            // Find the next similar title once. Emitting one arrival at
            // a time and searching again would exceed the pairing budget.
            let paired = if pair {
                (j..pj).find(|&n| {
                    moved_from[n].is_none()
                        && alike_with_budget(&old[o].text, &new[n].text, &mut cells)
                })
            } else {
                None
            };
            if let Some(n) = paired {
                steps.extend((j..n).map(arrival));
                steps.push(both(old, new, o, n));
                j = n + 1;
            } else {
                steps.push(step(Kind::Gone, Some(o), None));
            }
        }
        steps.extend((j..pj).map(arrival));
        if pi < old.len() {
            steps.push(both(old, new, pi, pj));
        }
        (i, j) = (pi + 1, pj + 1);
    }
    steps
}

/// Pair matching headlines outside the aligned sequence, once per occurrence.
fn find_moves(
    old: &[Headline],
    new: &[Headline],
    pairs: &[(usize, usize)],
    to: &mut [Option<usize>],
    from: &mut [Option<usize>],
    same_level: bool,
) {
    let mut lined_old = vec![false; old.len()];
    let mut lined_new = vec![false; new.len()];
    for &(i, j) in pairs {
        (lined_old[i], lined_new[j]) = (true, true);
    }
    let key = |h: &Headline| same_level.then_some(h.level);
    let mut came = HashMap::<_, VecDeque<usize>>::new();
    for (j, h) in new.iter().enumerate() {
        if !lined_new[j] && from[j].is_none() {
            came.entry((&h.text, h.note_bytes(), key(h)))
                .or_default()
                .push_back(j);
        }
    }
    for (i, h) in old.iter().enumerate() {
        if !lined_old[i] && to[i].is_none() {
            if let Some(j) = came
                .get_mut(&(&h.text, h.note_bytes(), key(h)))
                .and_then(VecDeque::pop_front)
            {
                (to[i], from[j]) = (Some(j), Some(i));
            }
        }
    }
}

/// Align the remaining headlines within each gap, preserving the known moves.
fn refine<'a, T: Eq + Hash>(
    anchors: &[(usize, usize)],
    old: &'a [Headline],
    new: &'a [Headline],
    to: &[Option<usize>],
    from: &[Option<usize>],
    key: impl Fn(&'a Headline) -> T,
) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    for (o, n) in anchors.iter().copied().chain([(old.len(), new.len())]) {
        if i < o && j < n {
            let ix: Vec<_> = (i..o).filter(|&k| to[k].is_none()).collect();
            let jx: Vec<_> = (j..n).filter(|&k| from[k].is_none()).collect();
            let a: Vec<_> = ix.iter().map(|&k| key(&old[k])).collect();
            let b: Vec<_> = jx.iter().map(|&k| key(&new[k])).collect();
            pairs.extend(align(&a, &b).into_iter().map(|(x, y)| (ix[x], jx[y])));
        }
        if o < old.len() {
            pairs.push((o, n));
        }
        (i, j) = (o + 1, n + 1);
    }
    pairs
}

fn step(kind: Kind, old: Option<usize>, new: Option<usize>) -> Step {
    Step { kind, old, new }
}

/// The step for a headline that both versions have at this place.
fn both(old: &[Headline], new: &[Headline], o: usize, n: usize) -> Step {
    let text = old[o].text != new[n].text;
    let level = old[o].level != new[n].level;
    let note = old[o].note_bytes() != new[n].note_bytes();
    let kind = match text || level || note {
        true => Kind::Changed { text, level, note },
        false => Kind::Same,
    };
    step(kind, Some(o), Some(n))
}

/// Above this many bytes, comparing two texts in order is costly enough to
/// rule out pairs with too few common bytes first.
const LONG_TEXT_HEURISTIC: usize = 254;

/// Two texts are much alike: what they have in common, in order, is at least
/// six tenths of the two together.
fn alike_with_budget(a: &[u8], b: &[u8], cells: &mut u64) -> bool {
    let needed = |common: usize| 10 * 2 * common >= 6 * (a.len() + b.len());
    // The shorter text is the most they can have in common.
    if a.is_empty() || b.is_empty() || !needed(a.len().min(b.len())) {
        return false;
    }
    let (head, tail) = crate::matching_ends(a, b, PartialEq::eq);
    let matched = head + tail;
    if needed(matched) {
        return true;
    }
    let (a, b) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    // For long titles, bound the common subsequence by counting matches
    // in any order (upper bound) and matching a prefix in order (lower).
    if a.len().max(b.len()) > LONG_TEXT_HEURISTIC {
        let mut counts = [0usize; 256];
        for &byte in a {
            counts[usize::from(byte)] += 1;
        }
        let mut possible = matched;
        let mut prefix = 0;
        for &byte in b {
            if a.get(prefix) == Some(&byte) {
                prefix += 1;
            }
            let left = &mut counts[usize::from(byte)];
            if *left > 0 {
                *left -= 1;
                possible += 1;
            }
        }
        if !needed(possible) {
            return false;
        }
        if needed(matched + prefix) {
            return true;
        }
        let Some(left) = cells.checked_sub(a.len() as u64 * b.len() as u64) else {
            return false;
        };
        *cells = left;
        return needed(matched + common_bytes(a, b));
    }
    needed(matched + lengths(a.iter(), b.iter())[b.len()] as usize)
}

/// Longest common subsequence of two byte strings, 64 columns at a time.
/// In each row of the usual lengths table, a column increases the length
/// by zero or one. Store just those increases as bits. For the next row,
/// each increase can move left to the first matching byte after the
/// previous increase (and one more can appear at the end).
fn common_bytes(a: &[u8], b: &[u8]) -> usize {
    let (rows, columns) = if a.len() < b.len() { (b, a) } else { (a, b) };
    let words = columns.len().div_ceil(64);
    let mut masks = vec![0u64; 256 * words];
    for (i, &byte) in columns.iter().enumerate() {
        masks[usize::from(byte) * words + i / 64] |= 1 << (i % 64);
    }
    let mut increases = vec![0u64; words];
    for &byte in rows {
        let start = usize::from(byte) * words;
        let mut carry = 1;
        let mut borrow = false;
        for (word, &matches) in increases.iter_mut().zip(&masks[start..]) {
            // Subtracting a one at each interval's start clears its
            // first set bit. Shift and subtract across word boundaries.
            let candidates = *word | matches;
            let starts = (*word << 1) | carry;
            carry = *word >> 63;
            let (difference, next) = candidates.borrowing_sub(starts, borrow);
            borrow = next;
            *word = candidates & !difference;
        }
    }
    increases
        .iter()
        .map(|word| word.count_ones() as usize)
        .sum()
}

/// How many headlines a save added, took away and changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub added: usize,
    pub gone: usize,
    /// With another text, level or note at their place.
    pub changed: usize,
    pub moved: usize,
    /// The first headline that is gone, in the old version.
    pub first_gone: Option<usize>,
}

impl Summary {
    /// Nothing that the outline holds differs: at most the cursor, what is
    /// open, or what is marked.
    pub fn nothing(&self) -> bool {
        self.added + self.gone + self.changed + self.moved == 0
    }
}

pub fn summary(steps: &[Step]) -> Summary {
    let mut sum = Summary::default();
    for step in steps {
        match step.kind {
            Kind::Same | Kind::MovedHere => {}
            Kind::Changed { .. } => sum.changed += 1,
            Kind::New => sum.added += 1,
            Kind::MovedAway => sum.moved += 1,
            Kind::Gone => {
                sum.gone += 1;
                sum.first_gone = sum.first_gone.or(step.old);
            }
        }
    }
    sum
}

/// A line of a note in two versions of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteLine<'a> {
    Same(&'a [u8]),
    Gone(&'a [u8]),
    New(&'a [u8]),
}

/// The lines of two versions of a note as one, lined up as headlines are.
pub fn note_lines<'a>(old: &'a [u8], new: &'a [u8]) -> Vec<NoteLine<'a>> {
    let lines = |note: &'a [u8]| -> Vec<&'a [u8]> {
        if note.is_empty() {
            return Vec::new();
        }
        crate::note::lines_of(note.strip_suffix(b"\r\n").unwrap_or(note))
    };
    let (old, new) = (lines(old), lines(new));
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    let end = (old.len(), new.len());
    for (pi, pj) in align(&old, &new).into_iter().chain([end]) {
        out.extend(old[i..pi].iter().map(|line| NoteLine::Gone(line)));
        out.extend(new[j..pj].iter().map(|line| NoteLine::New(line)));
        if pi < old.len() {
            out.push(NoteLine::Same(old[pi]));
        }
        (i, j) = (pi + 1, pj + 1);
    }
    out
}

/// Line two lists up: the pairs of places, in order, of a longest list of
/// items that both have in the same order. (What `diff` does with lines.)
pub fn align<T: Eq + Hash>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    // Each distinct item gets a number, so that comparing is cheap.
    let mut numbers: HashMap<&T, u32> = HashMap::new();
    let mut number = |item| {
        let next = numbers.len() as u32;
        *numbers.entry(item).or_insert(next)
    };
    let a: Vec<u32> = a.iter().map(&mut number).collect();
    let b: Vec<u32> = b.iter().map(&mut number).collect();
    let mut pairs = Vec::new();
    line_up(&a, &b, 0, 0, &mut pairs);
    pairs
}

/// `align` for `a` and `b`, which start at `a0` and `b0` of the whole lists.
fn line_up(a: &[u32], b: &[u32], a0: usize, b0: usize, pairs: &mut Vec<(usize, usize)>) {
    // What both start with and what both end with lines up as it is. After a
    // save that is nearly all of the outline.
    let (head, tail) = crate::matching_ends(a, b, PartialEq::eq);
    pairs.extend((0..head).map(|k| (a0 + k, b0 + k)));
    let (a, b, a0, b0) = (&a[head..], &b[head..], a0 + head, b0 + head);
    let (a_mid, b_mid) = (&a[..a.len() - tail], &b[..b.len() - tail]);
    middle(a_mid, b_mid, a0, b0, pairs);
    pairs.extend((0..tail).map(|k| (a0 + a_mid.len() + k, b0 + b_mid.len() + k)));
}

/// The part that neither starts nor ends alike, by halves (Hirschberg's way,
/// which needs room for one row of the table and not for all of it): cut `a`
/// in two, find where to cut `b` so that the two halves together have as much
/// in common as the whole, and line up each half.
fn middle(a: &[u32], b: &[u32], a0: usize, b0: usize, pairs: &mut Vec<(usize, usize)>) {
    if a.is_empty() || b.is_empty() {
        return;
    }
    if a.len() == 1 {
        if let Some(at) = b.iter().position(|y| *y == a[0]) {
            pairs.push((a0, b0 + at));
        }
        return;
    }
    // Items first seen in b have higher numbers than every item in a.
    // Entirely new sections can therefore skip the quadratic table.
    if a.iter().max() < b.iter().min() {
        return;
    }
    let half = a.len() / 2;
    let before = lengths(a[..half].iter(), b.iter());
    let after = lengths(a[half..].iter().rev(), b.iter().rev());
    let common = |cut: usize| before[cut] + after[b.len() - cut];
    let mut cut = 0;
    for at in 1..=b.len() {
        if common(at) > common(cut) {
            cut = at;
        }
    }
    // Keep only the cut while descending into smaller subproblems.
    drop((before, after));
    line_up(&a[..half], &b[..cut], a0, b0, pairs);
    line_up(&a[half..], &b[cut..], a0 + half, b0 + cut, pairs);
}

/// How much `a` has in common, in order, with each start of `b`: the last row
/// of the table of longest common subsequences. `[n]` is for the first `n`
/// items of `b`.
fn lengths<'a, T: PartialEq + 'a>(
    a: impl Iterator<Item = &'a T>,
    b: impl ExactSizeIterator<Item = &'a T> + Clone,
) -> Vec<u32> {
    let mut row = vec![0u32; b.len() + 1];
    for x in a {
        let mut diagonal = 0; // the row before, one to the left
        for (at, y) in b.clone().enumerate() {
            let above = row[at + 1];
            row[at + 1] = if x == y {
                diagonal + 1
            } else {
                above.max(row[at])
            };
            diagonal = above;
        }
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outline::Editor;
    use std::fs;
    use std::path::Path;

    fn alike(a: &[u8], b: &[u8]) -> bool {
        let mut cells = LONG_TITLE_CELLS;
        alike_with_budget(a, b, &mut cells)
    }

    #[test]
    fn long_titles_share_a_budget_only_for_the_expensive_search() {
        let a = [b"x".repeat(100), b"y".repeat(300)].concat();
        let b = [b"y".repeat(300), b"x".repeat(100)].concat();
        let mut cells = 400 * 400;
        assert!(alike_with_budget(&a, &b, &mut cells));
        assert_eq!(cells, 0);
        assert!(!alike_with_budget(&a, &b, &mut cells));
        assert!(alike_with_budget(&b, &a, &mut cells));
    }

    /// The longest common subsequence's length, from the whole table.
    fn longest(a: &[u8], b: &[u8]) -> usize {
        let mut table = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for i in 0..a.len() {
            for j in 0..b.len() {
                table[i + 1][j + 1] = match a[i] == b[j] {
                    true => table[i][j] + 1,
                    false => table[i][j + 1].max(table[i + 1][j]),
                };
            }
        }
        table[a.len()][b.len()]
    }

    #[test]
    fn two_lists_line_up_as_long_as_can_be() {
        assert_eq!(align::<u8>(&[], &[]), []);
        assert_eq!(align(b"abc", b""), []);
        assert_eq!(align(b"abc", b"abc"), [(0, 0), (1, 1), (2, 2)]);
        assert_eq!(align(b"abcd", b"acd"), [(0, 0), (2, 1), (3, 2)]);
        assert_eq!(align(b"xaby", b"abz"), [(1, 0), (2, 1)]);
        // Random lists of few distinct items: the pairs are of equal items, go
        // up in both, and are as many as the whole table says there can be.
        let mut seed: u32 = 1988;
        let mut next = move |below: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) % below
        };
        for round in 0..2000 {
            let kinds = 2 + round % 5;
            let a: Vec<u8> = (0..next(30)).map(|_| next(kinds) as u8).collect();
            let b: Vec<u8> = (0..next(30)).map(|_| next(kinds) as u8).collect();
            let pairs = align(&a, &b);
            assert!(pairs.iter().all(|&(i, j)| a[i] == b[j]), "{a:?} {b:?}");
            assert!(
                pairs.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1),
                "{a:?} {b:?} {pairs:?}"
            );
            let common = longest(&a, &b);
            assert_eq!(pairs.len(), common, "{a:?} {b:?} {pairs:?}");
            assert_eq!(
                alike(&a, &b),
                common != 0 && 20 * common >= 6 * (a.len() + b.len())
            );
        }
    }

    #[test]
    fn a_long_changed_section_with_only_its_ends_in_common() {
        let mut a = vec![b'a'; 20_000];
        let mut b = vec![b'b'; a.len()];
        assert!(!alike(&a, &b));
        a[0] = b'X';
        b[0] = b'X';
        a[19999] = b'Y';
        b[19999] = b'Y';
        assert_eq!(align(&a, &b), [(0, 0), (19999, 19999)]);
        b.copy_from_slice(&a);
        b[10_000] = b'b';
        assert!(alike(&a, &b));
    }

    #[test]
    fn byte_subsequences_match_the_full_table_across_word_boundaries() {
        for n in [0, 1, 63, 64, 65, 127, 128, 129, 257, 330] {
            let a: Vec<_> = (0..n).map(|i| (i * 13 % 17) as u8).collect();
            for b in [
                a.clone(),
                a.iter().rev().copied().collect(),
                vec![0xff; 300],
                (0..301).map(|i| (i * 5 % 17) as u8).collect(),
            ] {
                let common = longest(&a, &b);
                assert_eq!(common_bytes(&a, &b), common);
                assert_eq!(
                    alike(&a, &b),
                    common != 0 && 20 * common >= 6 * (a.len() + b.len())
                );
            }
        }
    }

    #[test]
    fn shifted_titles_at_the_field_limit() {
        let repeats = crate::format::MAX_FIELD_BYTES / 2;
        assert!(alike(&b"ab".repeat(repeats), &b"ba".repeat(repeats)));
    }

    #[test]
    fn texts_much_alike() {
        assert!(alike(b"C deepC2 deep", b"C deep"));
        assert!(alike(b"Call the plumber", b"Call the plumber Tuesday"));
        assert!(alike(b"milk", b"Milk"));
        assert!(!alike(b"Call the plumber", b"Buy a new ladder"));
        assert!(!alike(b"", b""));
        assert!(!alike(b"a", b""));
        assert!(!alike(b"a", b"a much longer text"));
    }

    fn outline(lines: &[(usize, &str, &str)]) -> Vec<Headline> {
        let mut ed = Editor::new();
        let mut made = Vec::new();
        for &(level, text, note) in lines {
            let mut h = ed.headlines()[0].clone();
            h.level = level;
            h.text = text.as_bytes().to_vec();
            h.note = (!note.is_empty()).then(|| note.as_bytes().to_vec());
            made.push(h);
        }
        ed.set_changed(false);
        made
    }

    #[test]
    fn a_renamed_headline_can_follow_a_long_run_of_additions() {
        let old = outline(&[(0, "Project 1", "")]);
        let mut new = vec![outline(&[(0, "unrelated", "")]).remove(0); 1024];
        new.extend(outline(&[(0, "Project 2", "")]));
        let steps = compare(&old, &new);
        assert_eq!(steps.len(), new.len());
        assert!(steps[..1024].iter().all(|s| s.kind == Kind::New));
        assert_eq!((steps[1024].old, steps[1024].new), (Some(0), Some(1024)));
    }

    /// The steps as `otl --diff` marks them, with the places in both versions.
    fn marks(old: &[Headline], new: &[Headline]) -> Vec<String> {
        let text = |h: &Headline| String::from_utf8_lossy(&h.text).into_owned();
        compare(old, new)
            .iter()
            .map(|s| {
                let (o, n) = (s.old.map(|o| &old[o]), s.new.map(|n| &new[n]));
                match s.kind {
                    Kind::Same => format!("  {}", text(n.unwrap())),
                    Kind::Gone => format!("- {}", text(o.unwrap())),
                    Kind::New => format!("+ {}", text(n.unwrap())),
                    Kind::MovedAway => format!("< {}", text(o.unwrap())),
                    Kind::MovedHere => format!("> {}", text(n.unwrap())),
                    Kind::Changed {
                        text: t,
                        level,
                        note,
                    } => {
                        let mut line = format!("~ {}", text(n.unwrap()));
                        if t {
                            line += &format!(" (was {})", text(o.unwrap()));
                        }
                        if level {
                            line += " (level)";
                        }
                        if note {
                            line += " (note)";
                        }
                        line
                    }
                }
            })
            .collect()
    }

    #[test]
    fn deleting_one_of_two_equal_titles_keeps_the_surviving_headline() {
        let old = outline(&[
            (0, "T", "lost"),
            (0, "A", ""),
            (0, "B", ""),
            (0, "T", "kept"),
        ]);
        for new in [
            vec![old[1].clone(), old[2].clone(), old[3].clone()],
            vec![old[3].clone(), old[1].clone(), old[2].clone()],
        ] {
            let lost = crate::lost::taken_away(&old, &new, "today");
            assert_eq!(lost.len(), 1);
            assert!(!lost[0].note_only);
            assert_eq!(lost[0].lines[0].note.as_deref(), Some(&b"lost"[..]));
            let added = summary(&compare(&new, &old));
            assert_eq!((added.added, added.gone, added.changed), (1, 0, 0));
        }
        let old = outline(&[(0, "A", ""), (1, "T", ""), (0, "T", "")]);
        let new = outline(&[(0, "A", ""), (0, "T", "")]);
        let lost = crate::lost::taken_away(&old, &new, "today");
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].under.as_deref(), Some(&b"A"[..]));
        let old = outline(&[(0, "T", "one"), (0, "T", "two")]);
        let new = outline(&[(0, "T", "edited"), (0, "T", "two")]);
        assert_eq!(marks(&old, &new), ["~ T (note)", "  T"]);
    }

    #[test]
    fn what_became_of_each_headline() {
        let old = outline(&[
            (0, "A", ""),
            (1, "B", "a note"),
            (1, "C", ""),
            (0, "D", ""),
            (1, "Call the plumber", ""),
            (1, "E", "one\r\ntwo"),
            (0, "F", ""),
        ]);
        // Nothing differs.
        assert!(compare(&old, &old).iter().all(|s| s.kind == Kind::Same));
        assert!(summary(&compare(&old, &old)).nothing());
        let new = outline(&[
            (0, "A", ""),
            (1, "C", ""),
            (0, "D", ""),
            (1, "Call the plumber Tuesday", ""),
            (2, "E", "one\r\nthree"),
            (1, "New", ""),
            (0, "F", ""),
            (1, "B", "a note"),
        ]);
        assert_eq!(
            marks(&old, &new),
            [
                "  A",
                "< B",
                "  C",
                "  D",
                "~ Call the plumber Tuesday (was Call the plumber)",
                "~ E (level) (note)",
                "+ New",
                "  F",
                "> B",
            ]
        );
        let sum = summary(&compare(&old, &new));
        assert_eq!((sum.added, sum.gone, sum.changed, sum.moved), (1, 0, 2, 1));
        assert_eq!(sum.first_gone, None);
        // The other way round, what was new is gone.
        assert_eq!(
            marks(&new, &old),
            [
                "  A",
                "> B",
                "  C",
                "  D",
                "~ Call the plumber (was Call the plumber Tuesday)",
                "~ E (level) (note)",
                "- New",
                "  F",
                "< B",
            ]
        );
        assert_eq!(summary(&compare(&new, &old)).first_gone, Some(5));
        // The same text with another note has not moved: it is gone and new.
        let noted = outline(&[(0, "A", ""), (0, "C", ""), (0, "B", "x")]);
        let other = outline(&[(0, "B", "y"), (0, "A", ""), (0, "C", "")]);
        assert_eq!(marks(&noted, &other), ["+ B", "  A", "  C", "- B"]);
        // A headline whose text changed waits for the new headlines before it.
        let old = outline(&[(0, "A", ""), (0, "Call the plumber", ""), (0, "Z", "")]);
        let new = outline(&[
            (0, "A", ""),
            (0, "First", ""),
            (0, "Second", ""),
            (0, "Call the plumber Tuesday", ""),
            (0, "Z", ""),
        ]);
        assert_eq!(
            marks(&old, &new),
            [
                "  A",
                "+ First",
                "+ Second",
                "~ Call the plumber Tuesday (was Call the plumber)",
                "  Z",
            ]
        );
        // From nothing, and to nothing.
        assert_eq!(marks(&[], &new[..2]), ["+ A", "+ First"]);
        assert_eq!(marks(&new[..2], &[]), ["- A", "- First"]);
        assert!(compare(&[], &[]).is_empty());
    }

    #[test]
    fn two_outlines_with_little_in_common_are_not_searched_for_changed_texts() {
        let texts = |tag: &str, count: usize| -> Vec<(usize, String, &str)> {
            (0..count)
                .map(|n| (0, format!("headline {tag} {n}"), ""))
                .collect()
        };
        let lines = |all: &[(usize, String, &str)]| {
            let all: Vec<(usize, &str, &str)> = all.iter().map(|l| (l.0, &l.1[..], l.2)).collect();
            outline(&all)
        };
        // 200 by 200 is searched: every text is like its partner.
        let (old, new) = (lines(&texts("a", 200)), lines(&texts("b", 200)));
        let sum = summary(&compare(&old, &new));
        assert_eq!((sum.changed, sum.gone, sum.added), (200, 0, 0));
        // 201 by 200 is not.
        let old = lines(&texts("a", 201));
        let sum = summary(&compare(&old, &new));
        assert_eq!((sum.changed, sum.gone, sum.added), (0, 201, 200));
    }

    #[test]
    fn the_lines_of_a_note_line_up() {
        use NoteLine::*;
        assert_eq!(note_lines(b"", b""), []);
        assert_eq!(note_lines(b"", b"one"), [New(b"one")]);
        assert_eq!(
            note_lines(b"one\r\ntwo\r\nthree", b"one\r\n2\r\nthree\r\nfour\r\n"),
            [
                Same(b"one"),
                Gone(b"two"),
                New(b"2"),
                Same(b"three"),
                New(b"four")
            ]
        );
        // An empty line is a line.
        assert_eq!(
            note_lines(b"a\r\n\r\nb", b"a\r\nb"),
            [Same(b"a"), Gone(b""), Same(b"b")]
        );
    }

    /// Every recording is an outline before and after known keys. For each:
    /// every headline of both versions has its one place in the steps, in
    /// order; what is called the same is the same, what is called moved has
    /// the same text and note, and nothing differs only if nothing does.
    #[test]
    fn the_recordings_compare_soundly() {
        let cases = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/cases");
        let mut compared = 0;
        for entry in fs::read_dir(cases).unwrap() {
            let dir = entry.unwrap().path();
            let (Ok(before), Ok(after)) =
                (fs::read(dir.join("in.OTL")), fs::read(dir.join("out.OTL")))
            else {
                continue; // a case that started without a file
            };
            let case = dir.file_name().unwrap().to_string_lossy().into_owned();
            let old = Editor::from_otl(&crate::format::legacy_fixture_to_new(&before).unwrap())
                .unwrap()
                .headlines()
                .to_vec();
            let new = Editor::from_otl(&crate::format::legacy_fixture_to_new(&after).unwrap())
                .unwrap()
                .headlines()
                .to_vec();
            let steps = compare(&old, &new);
            let places = |of: fn(&Step) -> Option<usize>, not: Kind| -> Vec<usize> {
                let here = steps.iter().filter(|s| s.kind != not);
                here.filter_map(of).collect()
            };
            assert_eq!(
                places(|s| s.old, Kind::MovedHere),
                (0..old.len()).collect::<Vec<_>>(),
                "{case}: the old version's headlines"
            );
            assert_eq!(
                places(|s| s.new, Kind::MovedAway),
                (0..new.len()).collect::<Vec<_>>(),
                "{case}: the new version's headlines"
            );
            let plain = |h: &Headline| (h.level, h.text.clone(), h.note_bytes().to_vec());
            for s in &steps {
                let (o, n) = (s.old.map(|o| &old[o]), s.new.map(|n| &new[n]));
                match s.kind {
                    Kind::Same => assert_eq!(plain(o.unwrap()), plain(n.unwrap()), "{case}"),
                    Kind::MovedAway | Kind::MovedHere => {
                        let (o, n) = (o.unwrap(), n.unwrap());
                        assert_eq!(
                            (&o.text, o.note_bytes()),
                            (&n.text, n.note_bytes()),
                            "{case}"
                        );
                    }
                    Kind::Changed {
                        text,
                        level,
                        note: noted,
                    } => {
                        let (o, n) = (o.unwrap(), n.unwrap());
                        assert!(text || level || noted, "{case}");
                        assert_eq!(text, o.text != n.text, "{case}");
                        assert_eq!(level, o.level != n.level, "{case}");
                        assert_eq!(noted, o.note_bytes() != n.note_bytes(), "{case}");
                    }
                    Kind::Gone => assert!(o.is_some() && n.is_none(), "{case}"),
                    Kind::New => assert!(o.is_none() && n.is_some(), "{case}"),
                }
            }
            let same = old.iter().map(plain).eq(new.iter().map(plain));
            assert_eq!(summary(&steps).nothing(), same, "{case}");
            // And back: what was new is gone, what was gone is new.
            let back = summary(&compare(&new, &old));
            let there = summary(&steps);
            assert_eq!(back.nothing(), there.nothing(), "{case}");
            compared += 1;
        }
        assert!(compared > 1000, "{compared} recordings compared");
    }
}
