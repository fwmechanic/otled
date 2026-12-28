//! Check the real editor bindings against both live test tools without X.
use std::process::Command;

#[test]
fn both_drivers_accept_the_editors_key_names() {
    let script = r#"
import runpy, sys
x = runpy.run_path('tools/skplus-keys.py')['x_key']
driver = runpy.run_path('tools/otled-pty.py')
pty = driver['key_bytes']
assert driver['sends'](['away:31'], None) == [b'\x1b[O', 31.0, b'\x1b[I']
assert driver['size']('100x30') == (100, 30)
for check, value in [('size', '0x1'), ('size', '10x65536'), ('delay', '-1'), ('delay', 'inf')]:
    try:
        driver[check](value)
        assert False, (check, value)
    except SystemExit:
        pass
queries = b"\x1b[c\x1b[?u\x1b[5n\x1b[5n"
expected = b"\x1b[?62;c\x1b[?0u\x1b[0n\x1b[0n"
assert driver['answers'](queries, 0) == expected
assert b''.join(driver['answers'](queries[:i+1],i) for i in range(len(queries))) == expected
from pathlib import Path
import tempfile
with tempfile.TemporaryDirectory() as folder:
    run = Path(folder)
    (run/'one').write_bytes(b"A\r\nB")
    (run/'two').write_bytes(b"C")
    actions = driver['sends']([f"paste:{run}/one", 'c-v', f"paste:{run}/two"], run)
    assert not (run/'paste.txt').exists()
    assert actions[0]() == b"\x1b[200~A\rB\x1b[201~"
    assert actions[1] == pty('c-v')
    assert (run/'paste.txt').read_bytes() == b"A\r\nB"
    assert actions[2]() == b"\x1b[200~C\x1b[201~"
    assert (run/'paste.txt').read_bytes() == b"C"
for token in sys.argv[1:]:
    assert x(token), token
    assert pty(token), token
assert x('kp-center') == ('KP_Begin', '')
assert pty('kp-center') == b'\x1b[E'
for i in range(1,13):
    assert x(f'F{i}') == x(f'f{i}')
    assert pty(f'F{i}') == pty(f'f{i}')
"#;
    let mut ed = otl::outline::Editor::new();
    let mut tokens = std::collections::BTreeSet::new();
    for _ in 0..2 {
        for group in ed.key_list() {
            for (keys, _) in &group.commands {
                for name in keys
                    .split([',', ' '])
                    .filter(|s| otl::key::Key::parse(s).is_some())
                {
                    tokens.insert(name.to_owned());
                }
            }
        }
        ed.key(otl::key::Key::parse("f9").unwrap());
    }
    assert!(tokens.contains("kp-center"));
    assert!(Command::new("python3")
        .args(["-B", "-c", script])
        .args(tokens)
        .status()
        .unwrap()
        .success());
}
