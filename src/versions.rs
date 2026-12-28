//! The versions of an outline that saves have replaced: where they are kept,
//! what they are named, and the list of them. `otled` keeps one at each save
//! (`src/bin/otled/file.rs`); `otl --history` and the editor read them.

use crate::outline::{headlines_from_otl, Headline};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use time::{OffsetDateTime, UtcOffset};

/// The folder beside the file that takes each version a save replaces. The name
/// and what goes into it are k_edit's, so that the two programs keep their old
/// versions alike.
pub const KEPT_DIR: &str = ".kbackup";

/// A time by this machine's clock, in its parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Local {
    pub year: i32,
    /// The month and the day of the month, each from 1.
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// The day of the week, from Sunday, which is 0.
    pub weekday: u8,
    /// How many seconds this machine's clock is ahead of the world's at that
    /// time (behind it, if the number is below zero).
    pub ahead: i32,
}

/// A time by this machine's clock. The C library knows the machine's zone,
/// and the `time` crate asks it, so that no code here is unsafe. Where the
/// library does not say, the time is the world's; a time that the calendar
/// has no year for (beyond 9999) is the first moment of 1970.
pub(crate) fn local_time(time: SystemTime) -> OffsetDateTime {
    let nanos = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    };
    let utc =
        OffsetDateTime::from_unix_timestamp_nanos(nanos).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    let ahead = UtcOffset::local_offset_at(utc).unwrap_or(UtcOffset::UTC);
    utc.checked_to_offset(ahead).unwrap_or(utc)
}

pub fn local(time: SystemTime) -> Local {
    let at = local_time(time);
    Local {
        year: at.year(),
        month: u8::from(at.month()),
        day: at.day(),
        hour: at.hour(),
        minute: at.minute(),
        second: at.second(),
        weekday: at.weekday().number_days_from_sunday(),
        ahead: at.offset().whole_seconds(),
    }
}

/// A time by this machine's clock as `YYYYMMDD_HHMMSS`, the end of a kept
/// version's name.
pub fn stamp(time: SystemTime) -> String {
    let at = local(time);
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}",
        at.year, at.month, at.day, at.hour, at.minute, at.second
    )
}

/// One version of an outline's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    /// What it is called in a list: for a kept version the end of its name,
    /// which is when it was written (`20261205_130411`, or `20261205_130411-2`
    /// for the second of two written within a second).
    pub name: String,
    pub path: PathBuf,
}

/// Never follow a replaced file or block on a FIFO with a backup name.
pub fn regular_file(path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular outline file",
        ));
    }
    Ok(file)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Series {
    pub entries: Vec<Version>,
    pub current: bool,
}

pub fn discover(path: &Path) -> io::Result<Series> {
    let mut entries = kept(path)?;
    let current = match fs::symlink_metadata(path).and_then(|meta| meta.modified()) {
        Ok(written) => {
            entries.push(Version {
                name: stamp(written),
                path: path.to_owned(),
            });
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    Ok(Series { entries, current })
}

pub struct Snapshot {
    pub bytes: Vec<u8>,
    pub lines: Vec<Headline>,
}

pub fn read_version(path: &Path) -> io::Result<Snapshot> {
    let mut bytes = Vec::new();
    regular_file(path)?.read_to_end(&mut bytes)?;
    let lines = headlines_from_otl(&bytes)?;
    Ok(Snapshot { bytes, lines })
}

pub struct Comparison {
    pub older: Option<Arc<Snapshot>>,
    pub newer: Arc<Snapshot>,
}

/// Stream adjacent readable versions. Report every gap even when the
/// caller filters the results. A bad entry never replaces the last good one.
pub fn adjacent(versions: &[Version]) -> impl Iterator<Item = (&Version, io::Result<Comparison>)> {
    let mut previous = None;
    versions.iter().map(move |version| {
        let result = read_version(&version.path).map(|snapshot| {
            let newer = Arc::new(snapshot);
            let older = previous.replace(Arc::clone(&newer));
            Comparison { older, newer }
        });
        (version, result)
    })
}

/// Path::file_name strips trailing slashes and "/.", even though
/// those spellings require a directory on disk.
pub fn has_filename(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    path.file_name().is_some() && !bytes.ends_with(b"/") && !bytes.ends_with(b"/.")
}

/// Resolve the outline's name for both saving and finding its backups. A
/// final symlink may name a file that has yet to be created or was removed.
pub fn outline_path(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_owned();
    for _ in 0..40 {
        match fs::canonicalize(&path) {
            Ok(path) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let folder = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        match fs::read_link(&path) {
            Ok(target) => path = folder.join(target),
            Err(e) if e.kind() == io::ErrorKind::NotFound && has_filename(&path) => {
                let name = path.file_name().ok_or(e)?;
                return Ok(fs::canonicalize(folder)?.join(name));
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("too many links to the outline"))
}

/// The kept versions of `file`, oldest first: what `.kbackup` beside it holds
/// under the file's name. None if there is no such folder.
pub fn kept(file: &Path) -> io::Result<Vec<Version>> {
    let Some(name) = file.file_name() else {
        return Ok(Vec::new());
    };
    let entries = match fs::read_dir(file.with_file_name(KEPT_DIR)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut versions = Vec::new();
    for entry in entries {
        let entry = entry?;
        let full = entry.file_name();
        let when = full
            .as_encoded_bytes()
            .strip_prefix(name.as_encoded_bytes())
            .and_then(|rest| rest.strip_prefix(b"."))
            .and_then(|suffix| std::str::from_utf8(suffix).ok());
        if let Some((when, key)) = when.and_then(|when| Some((when, written(when)?))) {
            let name = when.to_string();
            let path = entry.path();
            // A vanished or inaccessible entry is still a discovered
            // version. Its read error must reach the caller.
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            versions.push(((modified, key), Version { name, path }));
        }
    }
    versions.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(versions.into_iter().map(|(_, version)| version).collect())
}

/// The end of a kept version's name as what to sort by: `YYYYMMDD_HHMMSS`, and
/// the number behind it if there is one (`-2`).
fn written(when: &str) -> Option<(String, u32)> {
    let (stamp, n) = match when.split_once('-') {
        Some((stamp, n)) => (stamp, n.parse().ok()?),
        None => (when, 1),
    };
    let shaped = stamp.len() == 15
        && stamp.bytes().enumerate().all(|(at, b)| {
            if at == 8 {
                b == b'_'
            } else {
                b.is_ascii_digit()
            }
        });
    shaped.then(|| (stamp.to_string(), n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Duration;

    #[test]
    fn a_stamp_is_the_local_time() {
        // `date` knows this machine's clock by another road.
        for secs in [0u64, 86_400 * 200 + 12_345, 86_400 * 364 + 86_399] {
            let unix = 1_767_225_600 + secs;
            let date = Command::new("date")
                .args([format!("--date=@{unix}"), "+%Y%m%d_%H%M%S".to_string()])
                .output()
                .unwrap();
            let date = String::from_utf8(date.stdout).unwrap();
            let time = UNIX_EPOCH + Duration::from_secs(unix);
            assert_eq!(stamp(time), date.trim());
            assert_eq!(stamp(time).len(), 15);
        }
    }

    #[test]
    fn a_local_time_has_its_parts_as_the_c_library_has_them() {
        // In winter and in summer, and before 1970.
        for unix in [1_767_225_600i64, 1_784_505_600 + 45_296, -86_400 * 400 - 1] {
            let date = Command::new("date")
                .args([
                    format!("--date=@{unix}"),
                    "+%Y %-m %-d %-H %-M %-S %w %z".to_string(),
                ])
                .output()
                .unwrap();
            let date = String::from_utf8(date.stdout).unwrap();
            let parts: Vec<&str> = date.split_whitespace().collect();
            let time = match u64::try_from(unix) {
                Ok(after) => UNIX_EPOCH + Duration::from_secs(after),
                Err(_) => UNIX_EPOCH - Duration::from_secs(unix.unsigned_abs()),
            };
            let at = local(time);
            let shown = [
                at.year,
                at.month.into(),
                at.day.into(),
                at.hour.into(),
                at.minute.into(),
                at.second.into(),
                at.weekday.into(),
            ]
            .map(|part| part.to_string());
            assert_eq!(shown[..], parts[..7], "{unix}");
            // `-0730` is seven and a half hours behind.
            let (sign, digits) = parts[7].split_at(1);
            let hours: i32 = digits[..2].parse().unwrap();
            let minutes: i32 = digits[2..].parse().unwrap();
            let lead = hours * 3600 + minutes * 60;
            assert_eq!(at.ahead, if sign == "-" { -lead } else { lead }, "{unix}");
        }
    }

    #[test]
    fn a_time_beyond_the_calendar_s_years_is_the_first_moment_of_1970() {
        let far = UNIX_EPOCH + Duration::from_secs(400_000_000_000);
        assert_eq!(local(far), local(UNIX_EPOCH));
        assert_eq!(stamp(far), stamp(UNIX_EPOCH));
    }

    #[test]
    fn the_kept_versions_of_a_file_oldest_first() {
        let dir = crate::support::scratch("versions");
        let file = dir.join("OUTLINE.OTL");
        // No folder: none.
        assert_eq!(kept(&file).unwrap(), []);
        let kept_dir = dir.join(KEPT_DIR);
        fs::create_dir(&kept_dir).unwrap();
        for name in [
            "OUTLINE.OTL.20261205_130411",
            "OUTLINE.OTL.20261205_130411-2",
            "OUTLINE.OTL.20261205_130411-10",
            "OUTLINE.OTL.20251231_235959",
            "OUTLINE.OTL.20261205_090000",
            // Not this file's, and not a version's name.
            "OTHER.OTL.20261205_130411",
            "OUTLINE.OTL.20261205",
            "OUTLINE.OTL.2026120x_130411",
            "OUTLINE.OTL.20261205_130411-x",
            "OUTLINE.OTL",
        ] {
            let file = fs::File::create(kept_dir.join(name)).unwrap();
            // Identical mtimes exercise the timestamp and numeric suffix tie-break.
            file.set_modified(UNIX_EPOCH).unwrap();
        }
        use std::os::unix::ffi::OsStrExt;
        let raw = std::ffi::OsStr::from_bytes(b"\xff.OTL");
        let version = std::ffi::OsStr::from_bytes(b"\xff.OTL.20261205_130411");
        fs::write(kept_dir.join(version), []).unwrap();
        assert_eq!(kept(&dir.join(raw)).unwrap()[0].name, "20261205_130411");
        let versions = kept(&file).unwrap();
        let names: Vec<&str> = versions.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "20251231_235959",
                "20261205_090000",
                "20261205_130411",
                "20261205_130411-2",
                "20261205_130411-10",
            ]
        );
        assert_eq!(
            versions[0].path,
            kept_dir.join("OUTLINE.OTL.20251231_235959")
        );
        // After a clock change the later version can have the earlier name.
        fs::File::open(&versions[0].path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(3600))
            .unwrap();
        assert_eq!(kept(&file).unwrap().last(), Some(&versions[0]));
    }
}
