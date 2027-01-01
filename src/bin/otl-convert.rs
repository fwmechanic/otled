//! Convert legacy SideKick Plus `.OTL` files to the new `.otl` format.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use otl::format::{invalid, legacy_to_new};

#[cfg(test)]
#[path = "../../tests/support/legacy.rs"]
mod legacy;

fn convert_file(path: &Path) -> io::Result<PathBuf> {
    let source = fs::File::open(path)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    convert_open(path, source)
}

fn convert_open(path: &Path, mut source: fs::File) -> io::Result<PathBuf> {
    let error = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", path.display()));
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes).map_err(error)?;
    let mode = source.metadata().map_err(error)?.permissions().mode() & 0o777;
    let converted = legacy_to_new(&bytes).map_err(error)?;
    let target = path.with_extension("otl");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&target)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(
                    e.kind(),
                    format!(
                        "{}: target already exists; refusing to overwrite",
                        target.display()
                    ),
                )
            } else {
                io::Error::new(e.kind(), format!("{}: {e}", target.display()))
            }
        })?;
    let result = file
        .set_permissions(fs::Permissions::from_mode(mode))
        .and_then(|()| file.write_all(&converted));
    if let Err(e) = result {
        drop(file);
        let _ = fs::remove_file(&target);
        return Err(io::Error::new(
            e.kind(),
            format!("{}: {e}", target.display()),
        ));
    }
    Ok(target)
}

fn usage() -> io::Error {
    invalid("usage: otl-convert <legacy.OTL>...")
}

fn run() -> io::Result<()> {
    let mut args = env::args_os();
    let _prog = args.next();
    let files: Vec<PathBuf> = args.map(PathBuf::from).collect();
    if files.is_empty() {
        return Err(usage());
    }
    for file in &files {
        convert_file(file)?;
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("otl-convert: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
#[path = "../../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests {
    use super::*;
    use otl::format::{
        parse_otl, A_MARKED, A_NOINDENT, A_NOTE, LEGACY_MAGIC, SECTION_END, TEXT_END, WORD_CLOSED,
        WORD_OPEN,
    };

    use super::legacy::push_legacy_record;

    fn legacy_file() -> Vec<u8> {
        let mut buf = LEGACY_MAGIC.to_vec();
        buf.push(SECTION_END);
        push_legacy_record(&mut buf, b"", TEXT_END, 0, WORD_OPEN, -1, None).unwrap();
        push_legacy_record(
            &mut buf,
            b"Caf\x82 ",
            TEXT_END,
            A_NOINDENT | A_MARKED | 0x03,
            WORD_CLOSED,
            3,
            Some(b"note\r\n\x82"),
        )
        .unwrap();
        push_legacy_record(&mut buf, b"plain", TEXT_END, 0x05, WORD_OPEN, -2, None).unwrap();
        buf.push(SECTION_END);
        buf
    }

    #[test]
    fn converts_and_preserves_raw_records() {
        let dir = support::scratch("convert");
        let source = dir.join("Case.OTL");
        let legacy = legacy_file();
        fs::write(&source, &legacy).unwrap();

        let target = convert_file(&source).unwrap();
        assert_eq!(target, dir.join("Case.otl"));
        assert_eq!(fs::read(&source).unwrap(), legacy);

        let converted = fs::read(&target).unwrap();
        let outline = parse_otl(&converted, "latin1").unwrap();
        assert!(!outline.legacy);
        assert!(outline.anomalies.is_empty(), "{:?}", outline.anomalies);
        assert_eq!(outline.recs.len(), 2);

        let first = &outline.recs[0];
        assert_eq!(first.chars, b"Caf\x82 ");
        assert_eq!(first.attr, A_NOINDENT | A_MARKED | 0x03 | A_NOTE);
        assert_eq!(first.open_word, WORD_CLOSED);
        assert_eq!(first.delta, 3);
        let note: Vec<u8> = first
            .note
            .as_deref()
            .unwrap()
            .chars()
            .map(|c| c as u32 as u8)
            .collect();
        assert_eq!(note, b"note\r\n\x82");

        let second = &outline.recs[1];
        assert_eq!(second.chars, b"plain");
        assert_eq!(second.attr, 0x05);
        assert_eq!(second.open_word, WORD_OPEN);
        assert_eq!(second.delta, -2);
        assert!(second.note.is_none());
    }

    #[test]
    fn preserves_the_source_permission_bits() {
        let dir = support::scratch("convert-mode");
        let source = dir.join("private.OTL");
        fs::write(&source, legacy_file()).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();

        let target = convert_file(&source).unwrap();
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn replacement_cannot_supply_permissions_for_the_original_bytes() {
        let dir = support::scratch("convert-replaced");
        let path = dir.join("private.OTL");
        let bytes = legacy_file();
        fs::write(&path, &bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let source = fs::File::open(&path).unwrap();
        fs::rename(&path, dir.join("previous")).unwrap();
        fs::write(&path, b"public").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let target = convert_open(&path, source).unwrap();
        assert_eq!(fs::read(&target).unwrap(), legacy_to_new(&bytes).unwrap());
        assert_eq!(
            fs::metadata(target).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn refuses_to_overwrite_an_existing_target() {
        let dir = support::scratch("convert-existing");
        let source = dir.join("case.OTL");
        let target = dir.join("case.otl");
        let legacy = legacy_file();
        fs::write(&source, &legacy).unwrap();
        fs::write(&target, b"keep me").unwrap();

        let err = convert_file(&source).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(err.to_string().contains("refusing to overwrite"), "{err}");
        assert_eq!(fs::read(&target).unwrap(), b"keep me");
        assert_eq!(fs::read(&source).unwrap(), legacy);
    }

    #[test]
    fn rejects_non_legacy_input_without_writing() {
        let dir = support::scratch("convert-reject");
        for (name, bytes) in [
            (
                "new.OTL",
                vec![0x1a, 0x95, 0x01, 1, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff],
            ),
            ("scrambled.OTL", vec![0x41, 0x1a, 0x00]),
            ("garbage.OTL", b"not an outline".to_vec()),
        ] {
            let source = dir.join(name);
            fs::write(&source, &bytes).unwrap();
            let err = convert_file(&source).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{name}: {err}");
            assert!(!dir.join(name).with_extension("otl").exists());
            assert_eq!(fs::read(&source).unwrap(), bytes);
        }
    }
}
