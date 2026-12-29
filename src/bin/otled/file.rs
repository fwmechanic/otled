//! The outline's file: reading it, and saving it so that nothing is lost.

use otl::versions::{self, stamp as local_stamp, KEPT_DIR};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Bytes and metadata from the same open file.
struct Disk {
    bytes: Vec<u8>,
    meta: fs::Metadata,
}

impl Disk {
    // A rename in a writable directory can replace a read-only file.
    // Check both the mode and the caller's access before replacing it.
    fn writable(&self, path: &Path) -> io::Result<()> {
        use rustix::fs::{accessat, Access, AtFlags, CWD};
        if self.meta.permissions().readonly() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        accessat(CWD, path, Access::WRITE_OK, AtFlags::EACCESS).map_err(Into::into)
    }
}

impl PartialEq for Disk {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
            && self.meta.modified().ok() == other.meta.modified().ok()
            && self.meta.permissions() == other.meta.permissions()
    }
}

fn read_disk(path: &Path) -> io::Result<Option<Disk>> {
    let mut file = match versions::regular_file(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(Disk {
        bytes,
        meta: file.metadata()?,
    }))
}

/// Replace an existing file, leaving its previous contents at tmp when
/// the filesystem supports exchange. Check the actual displaced file
/// before discarding it, just in case another writer won the last race.
fn publish_existing(tmp: &Path, path: &Path) -> io::Result<bool> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        use rustix::io::Errno;
        match renameat_with(CWD, tmp, CWD, path, RenameFlags::EXCHANGE) {
            Ok(()) => return Ok(true),
            Err(Errno::NOTSUP | Errno::INVAL | Errno::NOSYS) => {}
            Err(e) => return Err(e.into()),
        }
    }
    fs::rename(tmp, path)?;
    Ok(false)
}

fn matches_disk(path: &Path, expected: &Disk) -> bool {
    read_disk(path).is_ok_and(|disk| disk.as_ref() == Some(expected))
}

/// Serialize otled writers on the directory, since replacing the file
/// changes its inode. Return the location of any displaced outside edit.
pub(crate) fn update_config(
    path: &Path,
    edit: impl FnOnce(&mut String) -> io::Result<()>,
) -> io::Result<Option<PathBuf>> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing config directory"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let dir = File::open(parent)?;
    dir.try_lock()?;
    let old = read_disk(path)?;
    let bytes = old.as_ref().map_or(&[][..], |disk| disk.bytes.as_slice());
    let mut text = std::str::from_utf8(bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        .to_owned();
    edit(&mut text)?;
    if bytes == text.as_bytes() {
        return Ok(None);
    }
    if let Some(disk) = &old {
        disk.writable(path)?;
    }
    let (tmp, mut file) = OutlineFile::temporary(path, Some(0o600))?;
    let result = (|| {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        let Some(expected) = old else {
            return publish_new(&tmp, path).map(|()| None);
        };
        if !matches_disk(path, &expected) {
            return Err(io::Error::other("configuration changed during update"));
        }
        if publish_existing(&tmp, path)?
            && (!matches_disk(&tmp, &expected) || fs::remove_file(&tmp).is_err())
        {
            return Ok(Some(tmp.clone()));
        }
        Ok(None)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[derive(Debug, PartialEq, Eq)]
pub enum Save {
    Saved,
    Changed,
    /// Another writer replaced the destination during publication. This is
    /// the actual displaced file, kept so the user can recover that edit.
    SavedWithConcurrentVersion(PathBuf),
}

/// An error in keeping the old version, saying that this is what failed.
fn not_kept(dir: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("no backup in {}: {e}", shown_path(dir)))
}

/// A new file for writing, which nobody may read who may not read the file it
/// stands for (`None`: there is none, and the file is as any new file).
fn create(path: &Path, mode: Option<u32>) -> io::Result<File> {
    let mut how = OpenOptions::new();
    how.write(true).create_new(true);
    if let Some(mode) = mode {
        how.mode(mode);
    }
    let file = how.open(path)?;
    if let Some(mode) = mode {
        if let Err(e) = file.set_permissions(fs::Permissions::from_mode(mode)) {
            let _ = fs::remove_file(path);
            return Err(e);
        }
    }
    Ok(file)
}

/// Move a completed new outline into place only if its name is still free.
fn publish_new(tmp: &Path, path: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        use rustix::io::Errno;
        match renameat_with(CWD, tmp, CWD, path, RenameFlags::NOREPLACE) {
            Err(Errno::NOTSUP | Errno::INVAL | Errno::NOSYS) => {}
            result => return result.map_err(Into::into),
        }
    }
    fs::hard_link(tmp, path)?;
    // The destination is already published. An unlink error only leaves
    // another name for the same file.
    let _ = fs::remove_file(tmp);
    Ok(())
}

// The sidecar stays in place across saves and sessions. Only the kernel lock
// confers ownership.
enum Access {
    Writer(File),
    Viewer(String),
    KeptVersion,
}

impl Drop for Access {
    fn drop(&mut self) {
        if let Self::Writer(lock) = self {
            // A concurrent spawn can hold a duplicate until exec. Unlock
            // now so reopening the outline needn't wait for that copy to
            // close. The last close still releases the lock on error or crash.
            let _ = lock.unlock();
        }
    }
}

impl Access {
    fn kept_path(path: &Path) -> bool {
        path.parent()
            .and_then(Path::file_name)
            .is_some_and(|dir| dir == KEPT_DIR)
    }

    fn open(path: &Path) -> Self {
        if Self::kept_path(path) {
            return Self::KeptVersion;
        }
        let sidecar = Self::sidecar(path);
        match Self::lock(&sidecar) {
            Ok(lock) => Self::Writer(lock),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                Self::Viewer("Another otled session is editing this outline".into())
            }
            Err(e) => Self::Viewer(format!("Cannot lock {}: {e}", shown_path(&sidecar))),
        }
    }

    const LOCK_SUFFIX: &str = ".lock";

    fn is_sidecar(path: &Path) -> bool {
        path.file_name().is_some_and(|name| {
            let name = name.as_encoded_bytes();
            name.starts_with(b".")
                && name.ends_with(Self::LOCK_SUFFIX.as_bytes())
                && name.len() > 1 + Self::LOCK_SUFFIX.len()
        })
    }

    fn sidecar(path: &Path) -> PathBuf {
        let mut name = std::ffi::OsString::from(".");
        name.push(path.file_name().unwrap_or_default());
        name.push(Self::LOCK_SUFFIX);
        path.with_file_name(name)
    }

    fn lock(path: &Path) -> io::Result<File> {
        let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32;
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(flags);
        let file = match options.open(path) {
            // A shared outline may have a sidecar created by another user.
            // Local flock also works on a read-only descriptor.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => OpenOptions::new()
                .read(true)
                .custom_flags(flags)
                .open(path)
                .or(Err(e))?,
            other => other?,
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() != 0 {
            return Err(io::Error::other("expected an empty regular lock file"));
        }
        file.try_lock()?;
        Ok(file)
    }
}

/// A path for a single terminal line. Preserve the distinction between
/// control characters, invalid UTF-8 and a literal question mark.
pub fn shown_path(path: &Path) -> String {
    match path.to_str() {
        Some(text) if !text.contains(char::is_control) && !text.starts_with('"') => text.to_owned(),
        _ => format!("{path:?}"),
    }
}

pub fn shown_filename(path: &Path) -> String {
    shown_path(Path::new(path.file_name().unwrap_or_default()))
}

pub fn is_outline(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "otl")
}

/// A log contains private text. Never append it to an outline, including
/// through a hard link, or create it at the path of a new outline.
pub fn open_keylog(path: &Path, active: Option<&OutlineFile>) -> io::Result<File> {
    let resolved = versions::outline_path(path)?;
    let outline = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a key log separate from outlines, locks and kept versions",
        )
    };
    if Access::kept_path(path)
        || Access::kept_path(&resolved)
        || is_outline(path)
        || Access::is_sidecar(path)
        || active.is_some_and(|file| file.path == resolved)
    {
        return Err(outline());
    }
    let mut file = OpenOptions::new()
        .mode(0o600)
        .create(true)
        .read(true)
        .append(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    // An empty sidecar reached by a hard link has no magic bytes. Even
    // one log entry would prevent the next session from locking it.
    if meta.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a key log without hard links",
        ));
    }
    if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "key logs contain headline text; use an owner-only regular file (chmod 600)",
        ));
    }
    // Check the descriptor we will write to, not a second path lookup.
    let mut prefix = [0; otl::format::MAGIC.len()];
    if meta.len() >= prefix.len() as u64 {
        file.read_exact(&mut prefix)?;
        if otl::format::has_otl_magic(&prefix) || otl::format::is_legacy(&prefix) {
            return Err(outline());
        }
    }
    Ok(file)
}

/// Existing regular `.otl` files directly in `dir`, without following into
/// subdirectories. A symbolic link counts as what it points to.
pub fn outlines_in(dir: &Path) -> io::Result<Vec<(PathBuf, Option<SystemTime>)>> {
    outlines_in_where(dir, |_, _| true)
}

fn outlines_in_where(
    dir: &Path,
    mut keep: impl FnMut(&Path, &fs::Metadata) -> bool,
) -> io::Result<Vec<(PathBuf, Option<SystemTime>)>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !is_outline(&path) {
            continue;
        }
        let meta = match path.metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                let name = shown_filename(&path);
                return Err(io::Error::new(e.kind(), format!("{name}: {e}")));
            }
        };
        if meta.is_file() && keep(&path, &meta) {
            paths.push((path, meta.modified().ok()));
        }
    }
    Ok(paths)
}

pub struct OutlineFile {
    access: Access,
    path: PathBuf,
    /// `None`: there was no such file.
    seen: Option<Disk>,
    // Remember tighter permissions even if a conflicting file disappears.
    observed_mode: Option<u32>,
    /// The exact version the pending overwrite question referred to.
    asked: Option<Option<Disk>>,
}

impl OutlineFile {
    /// The file's bytes, or `None` if there is no such file yet (a new outline).
    pub fn open(path: impl AsRef<Path>) -> io::Result<(OutlineFile, Option<Vec<u8>>)> {
        // A link is followed, so that a save replaces the file and not the link.
        let kept = Access::kept_path(path.as_ref());
        let path = versions::outline_path(path.as_ref())?;
        let file = Self::read_locked(kept, path)?;
        let bytes = file.seen.as_ref().map(|old| old.bytes.clone());
        Ok((file, bytes))
    }

    fn read_locked(kept: bool, path: PathBuf) -> io::Result<Self> {
        let access = if kept {
            Access::KeptVersion
        } else {
            Access::open(&path)
        };
        let seen = read_disk(&path)?;
        let mut file = Self {
            access,
            path,
            seen,
            observed_mode: None,
            asked: None,
        };
        file.check_access();
        Ok(file)
    }

    // A retry can succeed with more restrictive permissions than the
    // current file. Apply the same policy on open and after replacement.
    fn check_access(&mut self) {
        if let (Access::Writer(_), Some(disk)) = (&self.access, &self.seen) {
            if let Err(e) = disk.writable(&self.path) {
                self.access = Access::Viewer(format!("Cannot write this outline: {e}"));
            }
        }
    }

    // A writer may have replaced the file since this session read it.
    // Compare aliases with the current inode, even in a read-only viewer.
    fn current_id(&self) -> Option<(u64, u64)> {
        let meta = self.path.metadata().ok()?;
        Some((meta.dev(), meta.ino()))
    }

    pub fn other_outlines(&self) -> io::Result<Vec<(PathBuf, Option<SystemTime>)>> {
        let current = self.current_id();
        outlines_in_where(self.folder(), |path, meta| {
            path != self.path.as_path() && Some((meta.dev(), meta.ino())) != current
        })
    }

    /// Resolve an existing regular outline without creating or locking its
    /// sidecar.
    fn check_existing(path: &Path) -> io::Result<(bool, PathBuf, fs::Metadata)> {
        let kept = Access::kept_path(path);
        let resolved = versions::outline_path(path)?;
        let meta = fs::metadata(&resolved)?;
        if !meta.is_file() {
            return Err(io::Error::other("Expected a regular outline file"));
        }
        Ok((kept, resolved, meta))
    }

    /// Lock and read an existing outline, checking its existence and type
    /// first so a missing entry leaves no sidecar behind.
    fn lock_existing(kept: bool, resolved: PathBuf) -> io::Result<(OutlineFile, Vec<u8>)> {
        let file = Self::read_locked(kept, resolved)?;
        let bytes = file
            .seen
            .as_ref()
            .ok_or(io::ErrorKind::NotFound)?
            .bytes
            .clone();
        Ok((file, bytes))
    }

    /// Open a path that must already name a regular outline.
    pub fn open_existing(path: &Path) -> io::Result<(OutlineFile, Vec<u8>)> {
        let (kept, resolved, _) = Self::check_existing(path)?;
        Self::lock_existing(kept, resolved)
    }

    /// A switch requires an existing file. Keep the old lock held while
    /// acquiring the new one, and check the actual bytes under that lock.
    pub fn open_other(&self, path: &Path) -> io::Result<(OutlineFile, Vec<u8>)> {
        let (kept, resolved, meta) = Self::check_existing(path)?;
        if resolved == self.path || self.current_id() == Some((meta.dev(), meta.ino())) {
            return Err(io::Error::other("Already editing this outline"));
        }
        Self::lock_existing(kept, resolved)
    }

    /// The file is itself a version that a save kept: it is in a folder of
    /// kept versions. Such a file is looked at and not saved over.
    pub fn is_kept(&self) -> bool {
        matches!(self.access, Access::KeptVersion)
    }

    pub fn read_only_reason(&self) -> Option<&str> {
        match &self.access {
            Access::Viewer(reason) => Some(reason),
            _ => None,
        }
    }

    pub fn versions(&self) -> io::Result<versions::Series> {
        versions::discover(&self.path)
    }

    /// Keep the file as it was on disk (`old`: its bytes and what it was),
    /// which a save is about to replace: `.kbackup/NAME.YYYYMMDD_HHMMSS` beside
    /// it, the time being when that version was written, which the kept file
    /// has for its own time too. Nothing in the folder is ever written over: a
    /// name that is taken by other contents (two saves within a second) gets
    /// `-2`, `-3`.
    fn keep(&self, old: &[u8], was: &fs::Metadata) -> io::Result<()> {
        let dir = self.path.with_file_name(KEPT_DIR);
        match fs::create_dir(&dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let modified = was.modified()?;
        for n in 1.. {
            let kept = self.backup_name(&dir, modified, n);
            match create(&kept, self.mode(Some(was))) {
                Ok(mut file) => {
                    let written = (|| {
                        file.write_all(old)?;
                        file.set_modified(modified)?;
                        file.sync_all()
                    })();
                    if written.is_err() {
                        let _ = fs::remove_file(&kept);
                    }
                    return written;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    if read_disk(&kept).ok().flatten().is_some_and(|there| {
                        there.meta.modified().ok() == Some(modified) && there.bytes == old
                    }) {
                        break; // this version is kept already
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// F2, Ctrl+O and export resolve relative names beside this outline.
    /// A home reference follows the same rule as a URL in an open note.
    pub fn reference(&self, name: &str, home: &str) -> io::Result<PathBuf> {
        if name.starts_with("~/") {
            return otl::url::local_path(name, home)
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::other("Cannot resolve ~/ without an absolute HOME"));
        }
        Ok(self.folder().join(name))
    }

    /// Ctrl+O and export supply .otl if the filename has no extension.
    pub fn beside(&self, name: &str, home: &str) -> io::Result<PathBuf> {
        let name = name.trim();
        let mut path = self.reference(name, home)?;
        if path.extension().is_none() && versions::has_filename(Path::new(name)) {
            path.as_mut_os_string().push(".otl");
        }
        Ok(path)
    }

    /// The resolved path used for saves, with control characters made printable.
    pub fn display_name(&self) -> String {
        shown_path(&self.path)
    }

    /// The folder that the outline's file is in.
    pub fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new(""))
    }

    // Preserve the most restrictive permissions known at open and save.
    // A missing original must not turn a private file into a public one.
    fn mode(&self, current: Option<&fs::Metadata>) -> Option<u32> {
        self.seen
            .iter()
            .map(|d| &d.meta)
            .chain(current)
            .map(|meta| meta.permissions().mode() & 0o777)
            .chain(self.observed_mode)
            .reduce(|a, b| a & b)
    }

    fn source_mode(&self) -> io::Result<Option<u32>> {
        match fs::metadata(&self.path) {
            Ok(meta) => Ok(self.mode(Some(&meta))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(self.mode(None)),
            Err(e) => Err(e),
        }
    }

    /// Hold this writer and its exact observed contents through confirmation.
    pub fn export_target(&self, path: &Path) -> io::Result<Self> {
        let (mut target, _) = self.open_other(path)?;
        if target.is_kept() {
            return Err(io::Error::other("Cannot overwrite a kept version"));
        }
        if let Some(reason) = target.read_only_reason() {
            return Err(io::Error::other(reason.to_owned()));
        }
        target.check_export()?;
        // The source can be moved or become less private while the
        // destination question is open. Keep what we saw now as well.
        target.observed_mode = self.source_mode()?;
        Ok(target)
    }

    fn check_export(&self) -> io::Result<()> {
        let disk = self
            .asked
            .as_ref()
            .unwrap_or(&self.seen)
            .as_ref()
            .ok_or(io::ErrorKind::NotFound)?;
        let parsed = otl::format::parse_otl(&disk.bytes, "cp437")
            .map_err(|_| io::Error::other("Destination is not an outline"))?;
        if parsed.legacy {
            return Err(io::Error::other(
                "Destination is a legacy .OTL file; otled edits only new .otl files",
            ));
        }
        Ok(())
    }

    pub fn overwrite_export(
        &self,
        path: &Path,
        target: &mut Self,
        bytes: &[u8],
    ) -> io::Result<Save> {
        if fs::canonicalize(path)? != target.path
            || self
                .current_id()
                .is_some_and(|id| Some(id) == target.current_id())
        {
            return Err(io::Error::other("Export destination changed"));
        }
        let result = target.save_with_mode(bytes, true, self.source_mode()?)?;
        if result == Save::Changed {
            target.check_export()?;
        }
        Ok(result)
    }

    /// Write a new file. One that is there already is not written over: that
    /// is the error `AlreadyExists`, and the file stays as it is. Nobody may
    /// read the new file who may not read the outline's.
    pub fn write_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        // An outline may already be open for editing before its first save.
        // Reserve the destination as a writer does. publish_new still decides
        // whether the name is free at publication, including dangling links.
        match fs::symlink_metadata(path) {
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if Access::kept_path(path) {
            return Err(io::Error::other("Cannot export into kept versions"));
        }
        let target = versions::outline_path(path)?;
        if target == self.path {
            return Err(io::Error::other("Already editing this outline"));
        }
        let reservation = Access::open(&target);
        match &reservation {
            Access::Viewer(reason) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    reason.clone(),
                ))
            }
            Access::KeptVersion => {
                return Err(io::Error::other("Cannot export into kept versions"))
            }
            Access::Writer(_) => {}
        }
        let mode = self.source_mode()?;
        let (tmp, mut file) = Self::temporary(&target, mode)?;
        let written = file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| publish_new(&tmp, &target));
        if written.is_err() {
            let _ = fs::remove_file(tmp);
        }
        written
    }

    /// A swap leaves the actual displaced entry at `tmp`. Keep a concurrent
    /// version even when another program renamed it in after our final read.
    fn finish_swap(&self, tmp: &Path, expected: &Disk) -> Save {
        if matches_disk(tmp, expected) {
            // Its backup was written and synced before publication.
            if fs::remove_file(tmp).is_ok() {
                return Save::Saved;
            }
        } else if let Ok(meta) = fs::symlink_metadata(tmp) {
            if meta.is_file() {
                if let Ok(modified) = meta.modified() {
                    let dir = self.path.with_file_name(KEPT_DIR);
                    for n in 1.. {
                        let kept = self.backup_name(&dir, modified, n);
                        match publish_new(tmp, &kept) {
                            Ok(()) => return Save::SavedWithConcurrentVersion(kept),
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                            Err(_) => break,
                        }
                    }
                }
            }
        }
        // Publication succeeded. If archiving failed, leave the displaced
        // entry intact and show its exact location.
        Save::SavedWithConcurrentVersion(tmp.to_owned())
    }

    fn backup_name(&self, dir: &Path, modified: std::time::SystemTime, n: u64) -> PathBuf {
        let mut name = self.path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".{}", local_stamp(modified)));
        if n > 1 {
            name.push(format!("-{n}"));
        }
        dir.join(name)
    }

    /// Save. A save of what the file already holds does nothing: there is then
    /// no new version, and none to keep. Otherwise the new contents are written
    /// beside the file; the file as it was, if there was one, is kept as an old
    /// version (`keep`); then the new file is moved over it, so that the file is
    /// at every moment either the old one or the new one.
    pub fn save(&mut self, bytes: &[u8], confirmed: bool) -> io::Result<Save> {
        self.save_with_mode(bytes, confirmed, None)
    }

    fn conflict(&mut self, current: Option<Disk>) -> Save {
        self.observed_mode = self.mode(current.as_ref().map(|disk| &disk.meta));
        self.asked = Some(current);
        Save::Changed
    }

    fn save_with_mode(
        &mut self,
        bytes: &[u8],
        confirmed: bool,
        limit: Option<u32>,
    ) -> io::Result<Save> {
        match &self.access {
            Access::Writer(_) => {}
            Access::Viewer(reason) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    reason.clone(),
                ))
            }
            Access::KeptVersion => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "A kept version is not saved over",
                ))
            }
        }
        // A rename replaces the inode. Lock the stable directory for the duration
        // of this save so two editors check and replace the file in order.
        let folder = self.folder();
        let dir = File::open(if folder.as_os_str().is_empty() {
            Path::new(".")
        } else {
            folder
        })?;
        dir.lock()?;
        let old = read_disk(&self.path)?;
        self.observed_mode = self
            .mode(old.as_ref().map(|disk| &disk.meta))
            .into_iter()
            .chain(limit)
            .reduce(|a, b| a & b);
        let asked = self.asked.take();
        if let Some(disk) = &old {
            disk.writable(&self.path)?;
        }
        let expected = if confirmed {
            asked.as_ref().unwrap_or(&self.seen)
        } else {
            &self.seen
        };
        if &old != expected {
            return Ok(self.conflict(old));
        }
        let mode = self.observed_mode;
        if old.as_ref().is_some_and(|old| {
            old.bytes == bytes && mode == Some(old.meta.permissions().mode() & 0o777)
        }) {
            self.seen = old;
            return Ok(Save::Saved);
        }
        let (tmp, mut f) = Self::temporary(&self.path, mode)?;
        let result = (|| {
            f.write_all(bytes)?;
            f.sync_all()?;
            if let Some(old) = &old {
                self.keep(&old.bytes, &old.meta)
                    .map_err(|e| not_kept(&self.path.with_file_name(KEPT_DIR), e))?;
            }
            let meta = f.metadata()?;
            // Other programs may write without taking our directory lock.
            let current = read_disk(&self.path)?;
            if current != old {
                return Ok(self.conflict(current));
            }
            let mut saved = Save::Saved;
            if let Some(previous) = &old {
                match publish_existing(&tmp, &self.path) {
                    Ok(true) => saved = self.finish_swap(&tmp, previous),
                    Ok(false) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        return Ok(self.conflict(read_disk(&self.path)?));
                    }
                    Err(e) => return Err(e),
                }
            } else {
                // Publish a new outline only if its name is still free.
                match publish_new(&tmp, &self.path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        return Ok(self.conflict(read_disk(&self.path)?));
                    }
                    Err(e) => return Err(e),
                }
            }
            self.seen = Some(Disk {
                bytes: bytes.to_vec(),
                meta,
            });
            self.check_access();
            Ok(saved)
        })();
        // A successful rename has already consumed our file.
        if matches!(result, Err(_) | Ok(Save::Changed)) {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    fn temporary(target: &Path, mode: Option<u32>) -> io::Result<(PathBuf, File)> {
        for serial in 0u64.. {
            let path = target.with_file_name(format!(".otled-{}-{serial}.tmp", std::process::id()));
            if path == target {
                continue;
            }
            match create(&path, mode) {
                Ok(file) => return Ok((path, file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    use crate::support::scratch;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn configuration_updates_leave_external_edits_and_private_files_alone() {
        let dir = scratch("config");
        let path = dir.join("url-rules");
        fs::write(&path, "# initial").unwrap();
        let update = update_config(&path, |text| {
            text.push_str(" edit");
            fs::write(&path, "# changed outside")
        });
        assert!(update.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "# changed outside");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        let add = |text: &mut String| {
            text.push_str(" edit");
            Ok(())
        };
        assert_eq!(
            update_config(&path, add).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let link = dir.join("symlink");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(update_config(&link, add).is_err());
        assert!(link.is_symlink());
        assert_eq!(fs::read_to_string(&path).unwrap(), "# changed outside");
        assert_eq!(names(&dir), ["symlink", "url-rules"]);
    }

    /// A time some whole seconds after the start of 2026 (UTC).
    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_767_225_600 + secs)
    }

    fn written_at(path: &Path, time: SystemTime) {
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    #[test]
    fn is_outline_matches_only_lowercase_otl() {
        assert!(is_outline(Path::new("work.otl")));
        assert!(is_outline(Path::new("dir/work.otl")));
        assert!(!is_outline(Path::new("work.OTL")));
        assert!(!is_outline(Path::new("work.OtL")));
        assert!(!is_outline(Path::new("work")));
        assert!(!is_outline(Path::new("otl")));
    }

    #[test]
    fn key_log_refuses_new_and_legacy_outline_magic() {
        let dir = scratch("keylog-magic");
        for (name, bytes) in [
            (
                "new",
                &include_bytes!("../../../testdata/new_format/basic.otl")[..],
            ),
            (
                "legacy",
                &include_bytes!("../../../testdata/cases/view-close-all/in.OTL")[..],
            ),
        ] {
            let path = dir.join(name);
            fs::write(&path, bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(open_keylog(&path, None).is_err(), "{name}");
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn confirmations_cover_one_exact_disk_version() {
        let dir = scratch("confirm");
        let path = dir.join("T.otl");
        fs::write(&path, b"one").unwrap();
        // Start with a known mode even under a private umask.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        written_at(&path, at(0));
        let (mut file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        for (contents, confirmed) in [(b"two", false), (b"six", true)] {
            fs::write(&path, contents).unwrap();
            written_at(&path, at(0));
            assert_eq!(file.save(b"new", confirmed).unwrap(), Save::Changed);
            assert_eq!(fs::read(&path).unwrap(), contents);
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(file.save(b"new", true).unwrap(), Save::Changed);
        assert_eq!(file.save(b"new", true).unwrap(), Save::Saved);
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(
            fs::read(&file.versions().unwrap().entries[0].path).unwrap(),
            b"six"
        );
    }

    #[test]
    fn closing_an_outline_releases_its_lock_even_with_an_inherited_descriptor() {
        let dir = scratch("inherited-lock");
        let path = dir.join("T.otl");
        fs::write(&path, b"old").unwrap();
        let (writer, _) = OutlineFile::open(&path).unwrap();
        let Access::Writer(lock) = &writer.access else {
            panic!("first open must acquire the lock");
        };
        // Model a child spawned by another thread before exec closes its
        // copy of the descriptor. Keep the copy alive across the next open.
        let inherited = lock.try_clone().unwrap();
        drop(writer);
        let (next, _) = OutlineFile::open(&path).unwrap();
        assert_eq!(next.read_only_reason(), None);
        drop(inherited);
        let (viewer, _) = OutlineFile::open(&path).unwrap();
        assert!(viewer.read_only_reason().is_some());
    }

    #[test]
    fn simultaneous_opens_elect_one_writer_and_saves_keep_its_lock() {
        let dir = scratch("concurrent");
        let path = dir.join("T.otl");
        fs::write(&path, b"old").unwrap();
        let neighbors = [
            dir.join("T.otl.tmp"),
            dir.join(format!(".otled-{}-0.tmp", std::process::id())),
        ];
        for neighbor in &neighbors {
            fs::write(neighbor, b"existing").unwrap();
        }
        let alias = dir.join("alias.otl");
        std::os::unix::fs::symlink("T.otl", &alias).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let open = |path: &Path| {
            barrier.wait();
            OutlineFile::open(path.to_str().unwrap()).unwrap().0
        };
        let mut files = std::thread::scope(|scope| {
            let first = scope.spawn(|| open(&path));
            let second = open(&alias);
            [first.join().unwrap(), second]
        });
        files.sort_by_key(|f| f.read_only_reason().is_some());
        let [mut writer, mut viewer] = files;
        assert!(writer.read_only_reason().is_none() && viewer.read_only_reason().is_some());
        for contents in [b"one", b"two"] {
            assert_eq!(writer.save(contents, false).unwrap(), Save::Saved);
            let (third, bytes) = OutlineFile::open(alias.to_str().unwrap()).unwrap();
            assert!(third.read_only_reason().is_some());
            assert_eq!(bytes.unwrap(), contents);
        }
        drop(writer);
        assert_eq!(
            viewer.save(b"stale", true).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let (mut next, bytes) = OutlineFile::open(alias.to_str().unwrap()).unwrap();
        assert_eq!(bytes.unwrap(), b"two");
        assert_eq!(next.save(b"three", false).unwrap(), Save::Saved);
        for neighbor in &neighbors {
            assert_eq!(fs::read(neighbor).unwrap(), b"existing");
        }
        assert!(dir.join(".T.otl.lock").is_file());
        assert!(!dir.join(".alias.otl.lock").exists());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_swap_preserves_the_actual_file_it_displaced() {
        let dir = scratch("swap");
        let path = dir.join("T.otl");
        fs::write(&path, b"expected").unwrap();
        let (file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        let original = file.seen.as_ref().unwrap();
        file.keep(&original.bytes, &original.meta).unwrap();
        let (tmp, mut other) = OutlineFile::temporary(&file.path, None).unwrap();
        other.write_all(b"another writers version").unwrap();
        other
            .set_modified(original.meta.modified().unwrap())
            .unwrap();
        let Save::SavedWithConcurrentVersion(kept) = file.finish_swap(&tmp, original) else {
            panic!("the actual displaced version must be kept")
        };
        assert_eq!(kept.parent(), Some(dir.join(KEPT_DIR).as_path()));
        assert_eq!(fs::read(kept).unwrap(), b"another writers version");
        assert!(!tmp.exists());
    }

    #[test]
    fn returning_to_the_same_contents_creates_a_distinct_backup() {
        let dir = scratch("same-contents");
        let path = dir.join("T.otl");
        fs::write(&path, b"A").unwrap();
        for (millis, next) in [(0, b"B"), (100, b"A"), (200, b"C")] {
            written_at(&path, at(0) + Duration::from_millis(millis));
            let (mut file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
            assert_eq!(file.save(next, false).unwrap(), Save::Saved);
        }
        let (file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        let contents: Vec<_> = file
            .versions()
            .unwrap()
            .entries
            .into_iter()
            .map(|v| fs::read(v.path).unwrap())
            .collect();
        assert_eq!(contents, [b"A", b"B", b"A", b"C"]);
    }

    #[test]
    fn saving_a_dangling_alias_creates_its_target() {
        let dir = scratch("dangling");
        let alias = dir.join("alias");
        let target = dir.join("target.otl");
        std::os::unix::fs::symlink("target.otl", &alias).unwrap();
        let (mut file, bytes) = OutlineFile::open(alias.to_str().unwrap()).unwrap();
        assert!(bytes.is_none());
        assert_eq!(file.save(b"new", false).unwrap(), Save::Saved);
        assert!(alias.is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink("another", &target).unwrap();
        assert!(file.save(b"edit", false).is_err());
        assert!(target.is_symlink());
    }

    #[test]
    fn every_save_keeps_the_version_it_replaces() {
        let dir = scratch("kept");
        let path = dir.join("OUTLINE.otl");
        fs::write(&path, b"one").unwrap();
        written_at(&path, at(0));
        let (mut file, bytes) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        assert_eq!(bytes.as_deref(), Some(&b"one"[..]));
        assert_eq!(file.save(b"two", false).unwrap(), Save::Saved);
        drop(file);
        written_at(&path, at(3600));
        let (mut file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        assert_eq!(file.save(b"three", false).unwrap(), Save::Saved);
        assert_eq!(fs::read(&path).unwrap(), b"three");
        // The sidecar remains beside the outline across saves.
        assert_eq!(
            names(&dir),
            [".OUTLINE.otl.lock", ".kbackup", "OUTLINE.otl"]
        );
        let (one, two) = (
            format!("OUTLINE.otl.{}", local_stamp(at(0))),
            format!("OUTLINE.otl.{}", local_stamp(at(3600))),
        );
        let kept = dir.join(".kbackup");
        assert_eq!(names(&kept), [one.clone(), two.clone()]);
        assert_eq!(fs::read(kept.join(&one)).unwrap(), b"one");
        assert_eq!(fs::read(kept.join(&two)).unwrap(), b"two");
        // An old version has the time it was written, as its name says.
        let written = fs::metadata(kept.join(&one)).unwrap().modified().unwrap();
        assert_eq!(written, at(0));
    }

    #[test]
    fn a_save_of_what_the_file_holds_writes_and_keeps_nothing() {
        let dir = scratch("same");
        let path = dir.join("OUTLINE.otl");
        fs::write(&path, b"one").unwrap();
        written_at(&path, at(0));
        let (mut file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        assert_eq!(file.save(b"one", false).unwrap(), Save::Saved);
        assert_eq!(names(&dir), [".OUTLINE.otl.lock", "OUTLINE.otl"]);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), at(0));
        // Nor after a save that did write.
        assert_eq!(file.save(b"two", false).unwrap(), Save::Saved);
        assert_eq!(file.save(b"two", false).unwrap(), Save::Saved);
        assert_eq!(names(&dir.join(".kbackup")).len(), 1);
    }

    #[test]
    fn versions_written_in_the_same_second_are_all_kept() {
        let dir = scratch("second");
        let path = dir.join("OUTLINE.otl");
        let (mut file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        for contents in [&b"one"[..], b"two", b"three", b"four"] {
            assert_eq!(file.save(contents, false).unwrap(), Save::Saved);
            written_at(&path, at(0));
            drop(file);
            (file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        }
        let stamp = local_stamp(at(0));
        let kept = dir.join(".kbackup");
        let all = [
            format!("OUTLINE.otl.{stamp}"),
            format!("OUTLINE.otl.{stamp}-2"),
            format!("OUTLINE.otl.{stamp}-3"),
        ];
        assert_eq!(names(&kept), all);
        assert_eq!(fs::read(kept.join(&all[0])).unwrap(), b"one");
        assert_eq!(fs::read(kept.join(&all[1])).unwrap(), b"two");
        assert_eq!(fs::read(kept.join(&all[2])).unwrap(), b"three");
        // A version that is there already, under its name, is not kept twice:
        // an old version put back in the file's place with its time, and saved over.
        fs::copy(kept.join(&all[1]), &path).unwrap();
        written_at(&path, at(0));
        assert_eq!(file.save(b"five", false).unwrap(), Save::Changed);
        assert_eq!(file.save(b"five", true).unwrap(), Save::Saved);
        assert_eq!(names(&kept), all);
        assert_eq!(fs::read(&path).unwrap(), b"five");
    }

    #[test]
    fn outlines_in_lists_regular_otl_files_without_recursing_or_locking() {
        let dir = scratch("list-outlines");
        let sub = dir.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::create_dir(dir.join("folder.OTL")).unwrap();
        fs::write(dir.join("alpha.OTL"), b"one").unwrap();
        fs::write(dir.join("mixed.OtL"), b"two").unwrap();
        fs::write(dir.join("lower.otl"), b"three").unwrap();
        fs::write(dir.join("notes.txt"), b"not an outline").unwrap();
        fs::write(sub.join("nested.otl"), b"deep").unwrap();
        fs::write(sub.join("Upper.OTL"), b"upper").unwrap();
        std::os::unix::fs::symlink(dir.join("lower.otl"), dir.join("link.otl")).unwrap();
        std::os::unix::fs::symlink(dir.join("missing.otl"), dir.join("gone.otl")).unwrap();
        let alias = dir.join("alias");
        std::os::unix::fs::symlink(&sub, &alias).unwrap();

        let listed: Vec<_> = outlines_in(&dir)
            .unwrap()
            .into_iter()
            .map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(listed, ["link.otl", "lower.otl"]);
        assert!(!listed.iter().any(|name| name.ends_with(".lock")));
        assert_eq!(
            names(&dir),
            [
                "alias",
                "alpha.OTL",
                "folder.OTL",
                "gone.otl",
                "link.otl",
                "lower.otl",
                "mixed.OtL",
                "notes.txt",
                "sub"
            ]
        );
        assert_eq!(names(&sub), ["Upper.OTL", "nested.otl"]);

        let through_link: Vec<_> = outlines_in(&alias)
            .unwrap()
            .into_iter()
            .map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(through_link, ["nested.otl"]);
        assert_eq!(names(&sub), ["Upper.OTL", "nested.otl"]);
    }

    #[test]
    fn picker_recognizes_aliases_after_the_writer_replaces_a_viewed_file() {
        let dir = scratch("picker-alias");
        let path = dir.join("T.otl");
        let link = dir.join("alias.otl");
        let old = dir.join("old.otl");
        fs::write(&path, b"first").unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        fs::hard_link(&path, &old).unwrap();
        let (mut writer, _) = OutlineFile::open(&path).unwrap();
        let (view, _) = OutlineFile::open(&path).unwrap();
        assert!(view.other_outlines().unwrap().is_empty());
        assert_eq!(writer.save(b"second", false).unwrap(), Save::Saved);
        let others = view.other_outlines().unwrap();
        assert_eq!(others.len(), 1);
        assert_eq!(others[0].0, old);
        assert!(view.open_other(&link).is_err());
        assert_eq!(view.open_other(&old).unwrap().1, b"first");
    }

    #[test]
    fn outline_listing_propagates_metadata_errors_but_skips_gone_entries() {
        let dir = scratch("list-metadata-error");
        let path = dir.join("alpha.otl");
        fs::write(&path, b"one").unwrap();
        std::os::unix::fs::symlink("missing.otl", dir.join("gone.otl")).unwrap();
        let (file, _) = OutlineFile::open(&path).unwrap();
        assert!(file.other_outlines().unwrap().is_empty());

        let name = "lo\nop.otl";
        let looping = dir.join(name);
        std::os::unix::fs::symlink(name, &looping).unwrap();
        let expected = looping.metadata().unwrap_err().kind();
        for err in [
            outlines_in(&dir).unwrap_err(),
            file.other_outlines().unwrap_err(),
        ] {
            assert_eq!(err.kind(), expected, "{err}");
            assert!(err.to_string().starts_with("\"lo\\nop.otl\":"), "{err}");
        }
        drop(file);
    }

    #[test]
    fn a_new_outline_is_reserved_before_its_first_save() {
        let dir = scratch("reserved-new");
        let new = dir.join("new.otl");
        let open = || OutlineFile::open(new.to_str().unwrap()).unwrap().0;
        let (writer, mut viewer) = (open(), open());
        let (source, _) = OutlineFile::open(dir.join("source.otl").to_str().unwrap()).unwrap();
        assert!(writer.write_new(&new, b"partial").is_err());
        assert!(writer
            .write_new(&dir.join("./new.otl"), b"partial")
            .is_err());
        assert!(writer.read_only_reason().is_none());
        assert!(viewer.read_only_reason().is_some());
        assert!(source.write_new(&new, b"export").is_err());
        assert!(viewer.save(b"edit", false).is_err());
        drop(writer);
        assert!(viewer.write_new(&new, b"stale").is_err());
        assert!(!new.exists());
        viewer.write_new(&dir.join("copy.otl"), b"copy").unwrap();
        source.write_new(&new, b"export").unwrap();
        assert_eq!(fs::read(new).unwrap(), b"export");
    }

    #[test]
    fn a_read_only_outline_does_not_become_writable_by_renaming_over_it() {
        let dir = scratch("read-only");
        let path = dir.join("current.otl");
        fs::write(&path, b"original").unwrap();
        let mode = |bits| fs::set_permissions(&path, fs::Permissions::from_mode(bits)).unwrap();
        mode(0o444);
        let (mut viewer, bytes) = OutlineFile::open(&path).unwrap();
        assert_eq!(bytes.as_deref(), Some(&b"original"[..]));
        assert!(viewer.read_only_reason().is_some());
        assert_eq!(
            viewer.save(b"edit", true).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        // A viewer did not retain the writer's lock.
        mode(0o644);
        let (mut writer, _) = OutlineFile::open(&path).unwrap();
        assert!(writer.read_only_reason().is_none());
        mode(0o444);
        for confirmed in [false, true] {
            assert_eq!(
                writer.save(b"edit", confirmed).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert_eq!(fs::read(path).unwrap(), b"original");
        assert!(!dir.join(KEPT_DIR).exists());
    }

    #[test]
    fn export_remembers_tighter_source_permissions_at_the_question() {
        let dir = scratch("export-source");
        let path = dir.join("current.otl");
        let dest = dir.join("other.otl");
        for name in [&path, &dest] {
            fs::write(name, otl::outline::Editor::new().to_otl().unwrap()).unwrap();
            fs::set_permissions(name, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let (source, _) = OutlineFile::open(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut target = source.export_target(&dest).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(
            source
                .overwrite_export(&dest, &mut target, b"private")
                .unwrap(),
            Save::Saved
        );
        assert_eq!(dest.metadata().unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn missing_directory_names_do_not_create_regular_files() {
        let dir = scratch("missing-directory");
        let (source, _) = OutlineFile::open(dir.join("a.otl")).unwrap();
        for name in ["missing/", "missing/.", "missing//", ".", "..", "  "] {
            if name.starts_with("missing") {
                assert!(OutlineFile::open(dir.join(name)).is_err(), "{name}");
            }
            let dest = source.beside(name, "").unwrap();
            assert!(source.write_new(&dest, b"part").is_err(), "{name}");
        }
        assert_eq!(names(&dir), [".a.otl.lock"]);
    }

    #[test]
    fn confirmed_save_after_a_move_keeps_the_private_mode() {
        let dir = scratch("moved-owner");
        let path = dir.join("T.otl");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (mut file, _) = OutlineFile::open(&path).unwrap();
        fs::rename(&path, dir.join("moved")).unwrap();
        assert_eq!(file.save(b"new", false).unwrap(), Save::Changed);
        assert_eq!(file.save(b"new", true).unwrap(), Save::Saved);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn conflicting_file_disappears_after_tightening_permissions() {
        let dir = scratch("mode-retries");
        let path = dir.join("T.otl");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let (mut file, _) = OutlineFile::open(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(file.save(b"new", false).unwrap(), Save::Changed);
        fs::remove_file(&path).unwrap();
        assert_eq!(file.save(b"new", true).unwrap(), Save::Changed);
        assert_eq!(file.save(b"new", true).unwrap(), Save::Saved);
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn confirmed_save_after_chmod_keeps_the_private_mode() {
        let dir = scratch("chmod-owner");
        let path = dir.join("T.otl");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (mut file, _) = OutlineFile::open(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(file.save(b"old", false).unwrap(), Save::Changed);
        assert_eq!(file.save(b"old", true).unwrap(), Save::Saved);
        assert_eq!(file.save(b"new", false).unwrap(), Save::Saved);
        let kept = versions::kept(&path).unwrap();
        assert!(!kept.is_empty());
        for version in kept {
            assert_eq!(
                fs::metadata(version.path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn viewer_exports_keep_the_opened_files_permissions_after_a_move() {
        let dir = scratch("viewer-export");
        let path = dir.join("T.otl");
        fs::write(&path, b"private").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (_writer, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        let (view, bytes) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        assert!(view.read_only_reason().is_some());
        fs::rename(&path, dir.join("moved")).unwrap();
        for name in ["first", "second"] {
            let copy = view.beside(name, "").unwrap();
            view.write_new(&copy, bytes.as_ref().unwrap()).unwrap();
            assert_eq!(
                fs::metadata(copy).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::write(&path, b"replacement").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
    }

    #[test]
    fn an_unusable_lock_leaves_the_outline_readable_and_explains_why() {
        let dir = scratch("lock-error");
        let path = dir.join("T.otl");
        fs::write(&path, b"original").unwrap();
        let sidecar = dir.join(".T.otl.lock");
        fs::write(&sidecar, b"already in use").unwrap();
        let (mut view, bytes) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        assert_eq!(bytes.as_deref(), Some(&b"original"[..]));
        assert!(view.read_only_reason().unwrap().starts_with("Cannot lock"));
        assert_eq!(
            view.save(b"change", true).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read(sidecar).unwrap(), b"already in use");
        assert_eq!(fs::read(path).unwrap(), b"original");
    }

    #[test]
    fn a_new_file_has_nothing_to_keep() {
        let dir = scratch("new");
        let path = dir.join("fresh.otl");
        let (mut file, bytes) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        assert!(bytes.is_none());
        assert_eq!(file.save(b"made", false).unwrap(), Save::Saved);
        assert_eq!(fs::read(&path).unwrap(), b"made");
        assert_eq!(names(&dir), [".fresh.otl.lock", "fresh.otl"]);
    }

    #[test]
    fn an_occupied_backup_name_uses_the_next_suffix() {
        let dir = scratch("occupied");
        let path = dir.join("T.otl");
        fs::write(&path, b"old").unwrap();
        written_at(&path, at(0));
        let (mut file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        let kept = dir.join(KEPT_DIR);
        fs::create_dir(&kept).unwrap();
        let name = format!("T.otl.{}", local_stamp(at(0)));
        fs::create_dir(kept.join(&name)).unwrap();
        assert_eq!(file.save(b"new", false).unwrap(), Save::Saved);
        assert!(kept.join(&name).is_dir());
        assert_eq!(fs::read(kept.join(format!("{name}-2"))).unwrap(), b"old");
    }

    #[test]
    fn a_version_that_cannot_be_kept_is_not_replaced() {
        let dir = scratch("unkept");
        let path = dir.join("OUTLINE.otl");
        fs::write(&path, b"one").unwrap();
        fs::write(dir.join(".kbackup"), b"a file where the folder is to be").unwrap();
        let (mut file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        let why = file.save(b"two", false).unwrap_err().to_string();
        assert!(why.starts_with("no backup in "), "{why}");
        assert!(why.contains(".kbackup: "), "{why}");
        assert_eq!(fs::read(&path).unwrap(), b"one");
        assert_eq!(
            names(&dir),
            [".OUTLINE.otl.lock", ".kbackup", "OUTLINE.otl"]
        );
    }

    #[test]
    fn nobody_reads_a_kept_version_who_may_not_read_the_file() {
        let dir = scratch("private");
        let path = dir.join("OUTLINE.otl");
        fs::write(&path, b"one").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (mut file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        assert_eq!(file.save(b"two", false).unwrap(), Save::Saved);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        let kept = dir.join(".kbackup");
        assert_eq!(mode(&kept.join(&names(&kept)[0])), 0o600);
    }

    /// A new file goes beside the outline's unless its name says where, with
    /// `.otl` if the name has no extension.
    #[test]
    fn a_new_file_is_beside_the_outline() {
        let dir = scratch("beside");
        let path = dir.join("T.otl");
        fs::write(&path, b"outline").unwrap();
        let (file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        let dir = fs::canonicalize(&dir).unwrap();
        let beside = |name: &str| file.beside(name, "/home/me").unwrap();
        assert_eq!(beside("part"), dir.join("part.otl"));
        assert_eq!(beside(" part.otl "), dir.join("part.otl"));
        assert_eq!(beside("part.OTL"), dir.join("part.OTL"));
        assert_eq!(beside("notes.txt"), dir.join("notes.txt"));
        assert_eq!(beside("sub/part"), dir.join("sub/part.otl"));
        assert_eq!(beside("/else/part"), Path::new("/else/part.otl"));
        assert_eq!(beside("~/part"), Path::new("/home/me/part.otl"));
        assert_eq!(beside("~//part"), Path::new("/home/me/part.otl"));
        assert_eq!(beside("~/a.b/part"), Path::new("/home/me/a.b/part.otl"));
        // A folder is no file to write.
        assert_eq!(beside("sub/"), dir.join("sub/"));
    }

    /// A new file is written only where no file is: one that is there stays
    /// as it is. Nobody may read the new one who may not read the outline's.
    #[test]
    fn a_new_file_is_never_written_over_another() {
        let dir = scratch("write-new");
        let path = dir.join("T.otl");
        fs::write(&path, b"outline").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        let new = file.beside("part", "").unwrap();
        file.write_new(&new, b"a part").unwrap();
        assert_eq!(fs::read(&new).unwrap(), b"a part");
        assert_eq!(
            fs::metadata(&new).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Not over it, not over the outline's file, and not into a folder
        // that is not there.
        let again = file.write_new(&new, b"another").unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&new).unwrap(), b"a part");
        let own = file
            .write_new(&file.beside("T", "").unwrap(), b"another")
            .unwrap_err();
        assert_eq!(own.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"outline");
        let nowhere = file
            .write_new(&file.beside("sub/part", "").unwrap(), b"x")
            .unwrap_err();
        assert_eq!(nowhere.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            names(&dir),
            [".T.otl.lock", ".part.otl.lock", "T.otl", "part.otl"]
        );
    }

    #[test]
    fn a_write_by_someone_else_is_noticed() {
        let dir = scratch("other");
        let path = dir.join("OUTLINE.otl");
        fs::write(&path, b"one").unwrap();
        let (mut file, _) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        fs::write(&path, b"longer than one").unwrap();
        assert_eq!(file.save(b"ours", false).unwrap(), Save::Changed);
        fs::remove_file(&path).unwrap();
        assert_eq!(file.save(b"ours", false).unwrap(), Save::Changed);
    }

    #[test]
    fn a_save_goes_through_a_link_to_the_file() {
        let dir = scratch("link");
        let path = dir.join("real.otl");
        fs::write(&path, b"one").unwrap();
        let link = dir.join("link.otl");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let (mut file, _) = OutlineFile::open(link.to_str().unwrap()).unwrap();
        assert_eq!(file.save(b"two", false).unwrap(), Save::Saved);
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        // The old version is kept under the file's name, not the link's.
        let kept = names(&dir.join(".kbackup"));
        assert_eq!(kept.len(), 1);
        assert!(kept[0].starts_with("real.otl."), "{kept:?}");
    }
}
