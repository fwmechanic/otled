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
