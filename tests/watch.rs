use otl::{key::Key, outline::Editor};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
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

#[test]
fn archives_new_files_and_equal_length_note_edits_once() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let temp = std::env::temp_dir().join(format!("otl-watch-test-{}-{stamp}", std::process::id()));
    fs::create_dir(&temp).unwrap();
    let dir = temp.join("my outlines");
    let bin = temp.join("bin");
    fs::create_dir(&dir).unwrap();
    fs::create_dir(&bin).unwrap();
    symlink(env!("CARGO_BIN_EXE_otl"), bin.join("otl")).unwrap();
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
    let events = bin.join("inotifywait");
    fs::write(
        &events,
        r#"#!/bin/bash
set -eu
dir=${!#}
printf 'CLOSE_WRITE %s/.hidden.OTL\n' "$dir"
cp -- "$changed" "$dir/new.otL"
cp -- "$changed" "$dir/existing.OtL"
printf 'MOVED_TO %s/new.otL\nCLOSE_WRITE %s/existing.OtL\nCLOSE_WRITE %s/existing.OtL\n' "$dir" "$dir" "$dir"
"#,
    )
    .unwrap();
    fs::set_permissions(&events, fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap();
    let run = Command::new("timeout")
        .args(["10", "bash"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tools/watch-otl.sh"))
        .arg(&dir)
        .env("PATH", &path)
        .env("changed", changed)
        .env_remove("OTL_ARCHDIR")
        .env_remove("ALWAYS_ARCHIVE")
        .output()
        .unwrap();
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
    assert_eq!(files.len(), 4, "{display}");
    for stem in ["new", "existing"] {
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
    let run = Command::new("bash")
        .arg("tools/watch-otl.sh")
        .arg(dir.join("existing.OtL"))
        .env("PATH", &path)
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(7));
    let run = Command::new("bash")
        .arg("tools/watch-otl.sh")
        .arg(dir.join("existing.OtL"))
        .arg("--canon-no-notes")
        .env("PATH", &path)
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
printf '%s/extensionless\n' "$dir"
"#,
    )
    .unwrap();
    let original = temp.join("original");
    fs::write(&original, &old).unwrap();
    let run = Command::new("bash")
        .arg("tools/watch-otl.sh")
        .arg(&explicit)
        .env("PATH", &path)
        .env("original", original)
        .env("watched", temp.join("watched"))
        .env_remove("OTL_ARCHDIR")
        .env_remove("ALWAYS_ARCHIVE")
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
    assert_eq!(fs::read_dir(dir.join(".otl-archive")).unwrap().count(), 6);
    let alias = temp.join("alias");
    symlink(&dir, &alias).unwrap();
    let run = Command::new("bash")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tools/watch-otl.sh"))
        .arg(&dir)
        .env("PATH", &path)
        .env("OTL_ARCHDIR", alias)
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("archive folder"));
    fs::remove_dir_all(temp).unwrap();
}
