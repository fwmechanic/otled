//! Test directories shared by the library, binaries and integration tests.
//! Never clear a directory left by another run, even after PID reuse.

use std::fs;
use std::io;
use std::ops::Deref;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

pub struct ScratchDir(PathBuf);

pub fn scratch(name: &str) -> ScratchDir {
    assert!(!name.contains('/'));
    let root = std::env::temp_dir();
    for i in 0.. {
        let path = root.join(format!("otl-{}-{name}-{i}", std::process::id()));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return ScratchDir(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("Cannot create test folder {}: {e}", path.display()),
        }
    }
    unreachable!()
}

impl Deref for ScratchDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for ScratchDir {
    fn as_ref(&self) -> &Path {
        self
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
