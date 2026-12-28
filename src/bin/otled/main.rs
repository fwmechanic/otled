//! Terminal outliner for Sidekick Plus files. Open the outline and its
//! session lock before handing input, display and saves to the application.

#[cfg(test)]
#[path = "../../../tests/support/mod.rs"]
mod support;

mod app;
mod file;
mod keytest;
mod term;

const USAGE: &str = "\
Usage: otled [--indent N] FILE.OTL
       otled [--indent N] DIR
       otled --keytest

  --indent N   columns each level is indented by (0 to 8; SKPlus starts at 2)
  --keytest    ask for SKPlus's keys one at a time and say how each arrived

  A DIR chooses an existing .OTL file in that directory before opening it.

  OTLED_WIKI_COLOR in the environment names the color of the WikiWords, in
  place of amber: #rrggbb, or one of the terminal's colors (cyan, lightred)
  OTLED_KEYLOG in the environment names a file that gets a line for each key
  as the terminal sent it, with what the cursor's headline held after it";

fn fail(why: &str) -> ! {
    eprintln!("otled: {why}");
    std::process::exit(1);
}

fn main() {
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .unwrap_or_else(|_| fail("expected UTF-8 arguments"))
        })
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["--keytest"] => match keytest::run() {
            Ok(true) => {}
            Ok(false) => std::process::exit(1),
            Err(why) => fail(&why),
        },
        ["--indent", n, file] if !file.starts_with('-') => match n.parse::<usize>() {
            Ok(indent) if indent <= 8 => app::run(file, indent).unwrap_or_else(|why| fail(&why)),
            _ => fail("--indent takes a number from 0 to 8"),
        },
        [file] if !file.starts_with('-') => app::run(file, 2).unwrap_or_else(|why| fail(&why)),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}
