//! What `otl` and the editor share. Nothing here knows about a terminal.

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

pub mod command;
pub mod compare;
pub mod format;
mod history;
pub mod key;
pub mod lost;
pub mod note;
pub mod outline;
pub mod search;
pub mod tag;
pub mod url;
pub mod versions;
pub mod wiki;
mod word;

/// Count matching items at each end without counting any twice, even
/// for identical inputs. History also distinguishes equal-looking rows.
fn matching_ends<T>(a: &[T], b: &[T], equal: impl Fn(&T, &T) -> bool) -> (usize, usize) {
    let same = |&(x, y): &(&T, &T)| equal(x, y);
    let head = a.iter().zip(b).take_while(same).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(same)
        .count();
    (head, tail)
}
