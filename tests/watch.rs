use otl::{key::Key, outline::Editor};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

fn outline(last_line: &str) -> Vec<u8> {
    let mut ed = Editor::new();
    ed.paste("Topic").unwrap();
    ed.key(Key::parse("f9").unwrap());
    ed.paste(&format!("first line\n/note\n{last_line}"))
        .unwrap();
    ed.key(Key::parse("esc").unwrap());
    ed.to_otl().unwrap()
}

mod support;

/// Use this build of otl and a private event source. A broken pipe or
/// nonregular file must not hang a test or affect a live watcher.
fn watcher(temp: &Path) -> (PathBuf, impl Fn(&Path) -> Command) {
    let bin = temp.join("bin");
    fs::create_dir(&bin).unwrap();
    symlink(env!("CARGO_BIN_EXE_otl"), bin.join("otl")).unwrap();
    let events = bin.join("inotifywait");
    fs::write(&events, "#!/bin/bash\nexit 1\n").unwrap();
    fs::set_permissions(&events, fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap();
    (events, move |target| {
        // Keep raw path bytes out of timeout's argument list.
        let mut cmd = Command::new("timeout");
        cmd.args([
            "10",
            "bash",
            "-c",
            r#"exec bash tools/watch-otl.sh "$OTL_WATCH_TARGET" "$@""#,
            "watch",
        ])
        .env("OTL_WATCH_TARGET", target)
        .env("PATH", &path)
        .env_remove("OTL_ARCHDIR")
        .env_remove("ALWAYS_ARCHIVE");
        cmd
    })
}

#[test]
fn watcher_skips_a_legacy_only_decoder_on_path() {
    let temp = support::scratch("watch-decoder");
    let (events, watch) = watcher(&temp);
    symlink(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tools"),
        temp.join("tools"),
    )
    .unwrap();
    fs::create_dir_all(temp.join("target/release")).unwrap();
    let old = temp.join("bin/otl");
    fs::rename(&old, temp.join("target/release/otl")).unwrap();
    fs::write(&old, "#!/bin/bash\n[[ $(head -c 2) == $'\\x1a\\x93' ]]\n").unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(events, "#!/bin/bash\nexit 0\n").unwrap();
    let file = temp.join("work.otl");
    let bytes = outline("new format");
    fs::write(&file, &bytes).unwrap();
    let run = watch(&file).current_dir(&temp).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        fs::read(temp.join(".otl-watch/work.otl.bin")).unwrap(),
        bytes
    );
}

#[test]
fn archives_new_files_and_equal_length_note_edits_once() {
    let temp = support::scratch("watch");
    let dir = temp.join("my outlines");
    let (events, watch) = watcher(&temp);
    fs::create_dir(&dir).unwrap();
    let old = outline("private A");
    let new = outline("private B");
    fs::write(dir.join("existing.OtL"), &old).unwrap();
    fs::write(dir.join(".hidden.OTL"), &old).unwrap();
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        dir.join("pipe.OTL"),
        rustix::fs::Mode::RUSR,
    )
    .unwrap();
    let changed = temp.join("changed.OTL");
    fs::write(&changed, &new).unwrap();

    // The real watcher establishes its startup baseline and then consumes
    // these events. A duplicate event must not produce a second snapshot.
    fs::write(
        &events,
        r#"#!/bin/bash
set -eu
dir=${!#}
[[ "$*" == *"--format %f%0 --no-newline"* ]]
printf '.hidden.OTL\0'
cp -- "$changed" "$dir/new.otL"
cp -- "$changed" "$dir/existing.OtL"
odd=$'  multi\nline.OTL'
cp -- "$changed" "$dir/$odd"
printf '%s\0' new.otL existing.OtL existing.OtL "$odd"
"#,
    )
    .unwrap();
    let run = watch(&dir).env("changed", &changed).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let display = String::from_utf8(run.stdout).unwrap();
    assert!(display.contains("[note body omitted]"));
    assert!(!display.contains("private"), "{display}");
    let files: Vec<_> = fs::read_dir(dir.join(".otl-archive"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 6, "{display}");
    for stem in ["new", "existing", "  multi\nline"] {
        let own: Vec<_> = files
            .iter()
            .filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with(stem))
            .collect();
        let binary = own
            .iter()
            .find(|p| p.extension().unwrap().eq_ignore_ascii_case("OTL"))
            .unwrap();
        assert_eq!(fs::read(binary).unwrap(), new);
        let canon = own
            .iter()
            .find(|p| p.extension().unwrap() == "txt")
            .unwrap();
        assert!(fs::read_to_string(canon).unwrap().contains("private B"));
    }
    fs::write(&events, "#!/bin/bash\nexit 7\n").unwrap();
    let run = watch(&dir.join("existing.OtL")).output().unwrap();
    assert_eq!(run.status.code(), Some(7));
    let run = watch(&dir.join("existing.OtL"))
        .arg("--canon-no-notes")
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("canonical archive"));
    // Follow the target through an atomic replacement in a different folder.
    fs::rename(dir.join("existing.OtL"), dir.join("extensionless")).unwrap();
    let explicit = temp.join("alias.OTL");
    symlink(dir.join("extensionless"), &explicit).unwrap();
    fs::write(
        &events,
        r#"#!/bin/bash
set -eu
dir=${!#}
printf '%s' "$dir" > "$watched"
cp -- "$original" "$dir/tmp"
mv -- "$dir/tmp" "$dir/extensionless"
printf '%s\0' 'ignore.OTL' extensionless
"#,
    )
    .unwrap();
    let original = temp.join("original");
    fs::write(&original, &old).unwrap();
    let run = watch(&explicit)
        .env("original", original)
        .env("watched", temp.join("watched"))
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        fs::read_to_string(temp.join("watched")).unwrap(),
        dir.canonicalize().unwrap().to_string_lossy()
    );
    assert_eq!(fs::read_dir(dir.join(".otl-archive")).unwrap().count(), 8);
    let alias = temp.join("alias");
    symlink(&dir, &alias).unwrap();
    let run = watch(&dir).env("OTL_ARCHDIR", alias).output().unwrap();
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("archive folder"));
    // A valid component can be too long for either suffix. The binary
    // and canonical halves must still share one name, also on a repeat.
    let long = temp.join("long");
    fs::create_dir(&long).unwrap();
    fs::write(
        &events,
        r#"#!/bin/bash
set -eu
dir=${!#}
cp -- "$changed" "$dir/$name"
printf '%s\0' "$name" "$name"
"#,
    )
    .unwrap();
    for name in [
        format!("{}.OTL", "a".repeat(226)),
        format!("{}.OTL", "é".repeat(125)),
    ] {
        let run = watch(&long)
            .env("name", &name)
            .env("changed", &changed)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let pair = long.join(".otl-archive/long").join(&name);
        let files = fs::read_dir(pair)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 2);
        let binary = files
            .iter()
            .find(|p| p.extension().unwrap() == "OTL")
            .unwrap();
        assert_eq!(fs::read(binary).unwrap(), new);
        assert!(fs::read_to_string(binary.with_extension("canon.txt"))
            .unwrap()
            .contains("private B"));
    }
    // The default archive can itself be a link back to the watched
    // folder, including one created after the watcher starts.
    let looping = temp.join("loop");
    fs::create_dir(&looping).unwrap();
    for late in [true, false] {
        fs::write(
            &events,
            r#"#!/bin/bash
set -eu
dir=${!#}
ln -s . "$dir/.otl-archive"
cp -- "$changed" "$dir/source.OTL"
printf 'source.OTL\0'
"#,
        )
        .unwrap();
        let run = watch(&looping).env("changed", &changed).output().unwrap();
        assert!(!run.status.success(), "late={late}");
        assert!(String::from_utf8_lossy(&run.stderr).contains("archive folder"));
        assert_eq!(fs::read_dir(&looping).unwrap().count(), 3);
    }
}

#[test]
fn watcher_streams_snapshots_even_when_paths_are_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let temp = support::scratch("watch-bytes");
    let (events, watch) = watcher(&temp);
    fs::write(
        &events,
        r#"#!/bin/bash
set -eu
dir=${!#}
cp -- "$changed" "$dir/$name"
printf '%s\0' "$name"
"#,
    )
    .unwrap();
    let changed = temp.join("new");
    fs::write(&changed, outline("private B")).unwrap();
    let name = OsStr::from_bytes(b"raw-\xff.OTL");
    for dir in [
        temp.join("ascii"),
        temp.join(OsStr::from_bytes(b"raw-\xff")),
    ] {
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(name), outline("private A")).unwrap();
        let run = watch(&dir)
            .env("name", name)
            .env("changed", &changed)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            String::from_utf8_lossy(&run.stdout).contains("Canonical diff: (none)"),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(fs::read_dir(dir.join(".otl-archive")).unwrap().count(), 2);
    }
}

#[test]
fn watcher_never_uses_the_source_or_a_pipe_as_its_baseline() {
    let temp = support::scratch("state");
    let (events, watch) = watcher(&temp);
    fs::write(
        &events,
        r#"#!/bin/bash
printf '%s\0' "$name"
"#,
    )
    .unwrap();
    let bytes = outline("sentinel");
    for kind in ["long", "directory", "alias", "pipe"] {
        let dir = temp.join(kind);
        let state = dir.join(".otl-watch");
        let name = if kind == "long" {
            format!("{}.OTL", "A".repeat(250))
        } else {
            "real.OTL".to_owned()
        };
        fs::create_dir(&dir).unwrap();
        let source = dir.join(&name);
        fs::write(&source, &bytes).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).unwrap();
        let before = fs::metadata(&source).unwrap();
        if kind != "directory" {
            fs::create_dir(&state).unwrap();
        }
        let base = state.join(format!("{name}.bin"));
        match kind {
            "directory" => symlink(&dir, &state).unwrap(),
            "long" => symlink(&dir, state.join("long")).unwrap(),
            "alias" => fs::hard_link(&source, base).unwrap(),
            _ => rustix::fs::mkfifoat(rustix::fs::CWD, base, rustix::fs::Mode::RUSR).unwrap(),
        }
        for target in [&source, &dir] {
            let result = watch(target).env("name", &name).output().unwrap();
            let after = fs::metadata(&source).unwrap();
            assert_eq!(
                (after.ino(), after.mode()),
                (before.ino(), before.mode()),
                "{kind}"
            );
            assert_eq!(fs::read(&source).unwrap(), bytes);
            assert_eq!(result.status.code(), Some(1), "{kind}");
            assert!(
                String::from_utf8_lossy(&result.stderr).contains("baseline"),
                "{kind}"
            );
        }
    }
}
