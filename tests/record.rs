//! The recording protocol without DOSBox or an X display.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

mod support;

#[test]
fn a_recording_uses_one_input_and_owns_the_output_until_it_has_read_the_screen() {
    let temp = support::scratch("record");
    let tools = temp.join("tools");
    fs::create_dir(&tools).unwrap();
    for name in ["skplus-output.sh", "skplus-record.sh"] {
        fs::copy(format!("tools/{name}"), tools.join(name)).unwrap();
    }
    let stand_in = |name: &str, text: &str| {
        let path = tools.join(name);
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    };
    stand_in(
        "skplus-run.sh",
        r#"#!/bin/bash
set -eu
REPO=$PWD
source tools/skplus-output.sh
if [[ $2 != new ]]; then printf changed > "$2"; fi
skplus_output "$1" "$2"
if [[ $2 == new ]]; then
  printf blank > "$SKPLUS_OUT/$1.OTL"
else
  cp "$SKPLUS_STAGE/in.OTL" "$SKPLUS_OUT/$1.OTL"
fi
if [[ $3 == empty ]]; then : > "$SKPLUS_OUT/$1.OTL"; fi
touch "$SKPLUS_OUT/${1}_a.png"
if [[ $3 != missing ]]; then touch "$SKPLUS_OUT/${1}_b.png"; fi
"#,
    );
    stand_in(
        "skplus-screen.py",
        r#"#!/bin/bash
set -eu
# A separate run cannot replace this result while the parent consumes it.
if flock -n "$SKPLUS_OUT/demo.lock" true; then exit 1; fi
[[ $# == 3 && -f $2 && -f $3 ]]
echo 'cursor: row 1 col 4'
"#,
    );
    let record = |file: &str, key: &str| {
        Command::new("bash")
            .current_dir(&temp)
            .args(["tools/skplus-record.sh", "demo", file, key])
            .output()
            .unwrap()
    };
    let input = temp.join("given.OTL");
    let case = temp.join("testdata/cases/demo");
    fs::write(&input, "original").unwrap();
    let run = record("given.OTL", "down");
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(fs::read(input).unwrap(), b"changed");
    for name in ["in.OTL", "out.OTL"] {
        assert_eq!(fs::read(case.join(name)).unwrap(), b"original");
    }
    // A missing picture cannot be borrowed from the previous run.
    for bad in ["missing", "empty"] {
        assert!(!record("new", bad).status.success(), "{bad}");
        assert_eq!(fs::read(case.join("in.OTL")).unwrap(), b"original");
    }
    assert_eq!(fs::read(case.join("keys.txt")).unwrap(), b"down\n");
    assert_eq!(fs::read(case.join("out.OTL")).unwrap(), b"original");
    assert!(record("new", "up").status.success());
    assert!(!case.join("in.OTL").exists());
    assert_eq!(fs::read(case.join("out.OTL")).unwrap(), b"blank");
}

#[test]
fn test_folders_leave_existing_names_alone() {
    let first = support::scratch("reused");
    fs::write(first.join("keep"), "untouched").unwrap();
    let second = support::scratch("reused");
    assert_ne!(first.as_ref(), second.as_ref());
    drop(second);
    assert_eq!(fs::read(first.join("keep")).unwrap(), b"untouched");
}
