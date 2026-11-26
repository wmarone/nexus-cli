//! Tabs in the config file. YAML allows only spaces for indentation, and the
//! parser's message does not say that a tab is the cause, so the file is
//! checked before it is loaded, and a fix offered.

use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde_yaml_ng::Value;

use crate::config::Config;

/// Tab widths to try, the likeliest first.
const WIDTHS: [usize; 3] = [4, 2, 8];
/// Most line numbers to list in the warning.
const LINES_SHOWN: usize = 5;

/// Warn about tabs in the indentation of the file at `path`, and offer to
/// replace them. `ask` puts a yes-or-no question, returning `None` if nobody
/// can answer. A file that cannot be read is left for the loader to report.
pub fn check(path: &Path, ask: impl FnOnce(&str) -> Option<bool>) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let lines = lines_with_tabs(&text);
    if lines.is_empty() {
        return;
    }
    let name = path.display();
    eprintln!(
        "nexus-cli: warning: {name}: tab in the indentation on {}; YAML only allows spaces there",
        describe(&lines)
    );
    let fixed = match replace(&text, path.parent().unwrap_or(Path::new("."))) {
        Ok(fixed) => fixed,
        Err(why) => return eprintln!("nexus-cli: warning: cannot replace the tabs automatically: {why}"),
    };
    match ask("Replace the tabs with spaces? A copy of the original is kept. [y/N] ") {
        Some(true) => match save(path, &text, &fixed) {
            Ok(backup) => eprintln!("nexus-cli: tabs replaced; the original is in {}", backup.display()),
            Err(e) => eprintln!("nexus-cli: warning: cannot replace the tabs: {e}"),
        },
        Some(false) => {}
        None => eprintln!("nexus-cli: run from a terminal to be offered a fix"),
    }
}

/// Ask on the terminal. `None` if input or messages are redirected.
pub fn ask_terminal(question: &str) -> Option<bool> {
    let input = io::stdin();
    if !input.is_terminal() || !io::stderr().is_terminal() {
        return None;
    }
    eprint!("nexus-cli: {question}");
    let mut answer = String::new();
    input.read_line(&mut answer).ok()?;
    Some(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// The start of `line` that YAML reads as layout: spaces, tabs and list
/// dashes.
fn indentation(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut end = 0;
    while end < bytes.len() {
        match bytes[end] {
            b' ' | b'\t' => end += 1,
            b'-' if matches!(bytes.get(end + 1), Some(b' ' | b'\t')) => end += 1,
            _ => break,
        }
    }
    &line[..end]
}

/// The numbers, from 1, of the lines with a tab in their indentation.
fn lines_with_tabs(text: &str) -> Vec<usize> {
    text.split('\n')
        .enumerate()
        .filter(|(_, line)| indentation(line).contains('\t'))
        .map(|(i, _)| i + 1)
        .collect()
}

fn describe(lines: &[usize]) -> String {
    match lines {
        [one] => format!("line {one}"),
        [first, .., last] if last - first + 1 == lines.len() => format!("lines {first} to {last}"),
        _ => {
            let shown: Vec<String> = lines.iter().take(LINES_SHOWN).map(usize::to_string).collect();
            let rest = lines.len() - shown.len();
            let more = if rest > 0 { format!(" and {rest} more") } else { String::new() };
            format!("lines {}{more}", shown.join(", "))
        }
    }
}

/// `text` with the tabs in its indentation replaced by spaces, up to tab
/// stops every `width` columns. Nothing else changes.
fn expand(text: &str, width: usize) -> String {
    let expand_line = |line: &str| {
        let indent = indentation(line);
        let mut out = String::with_capacity(line.len());
        for c in indent.chars() {
            if c == '\t' {
                // The indentation is ASCII, so its length is the column.
                let spaces = width - out.len() % width;
                out.extend(std::iter::repeat_n(' ', spaces));
            } else {
                out.push(c);
            }
        }
        out + &line[indent.len()..]
    };
    text.split('\n').map(expand_line).collect::<Vec<_>>().join("\n")
}

/// `text` with those tabs replaced, or why that cannot be done without
/// guessing what was meant. The tab width is not recorded in a file, so each
/// likely one is tried.
fn replace(text: &str, base: &Path) -> Result<String, &'static str> {
    let read = |t: &str| serde_yaml_ng::from_str::<Value>(t).ok();
    let mut choices: Vec<(String, Value)> =
        WIDTHS.iter().map(|&w| expand(text, w)).filter_map(|t| read(&t).map(|v| (t, v))).collect();
    if let Some(original) = read(text) {
        // The file already reads, so what it says must not change.
        choices.retain(|(_, v)| *v == original);
        if choices.is_empty() {
            return Err("that would change a value in the file");
        }
    } else {
        // Prefer the widths that make a valid config.
        let valid = |t: &str| Config::parse(t, base).is_ok();
        if choices.iter().any(|(t, _)| valid(t)) {
            choices.retain(|(t, _)| valid(t));
        }
    }
    let mut choices = choices.into_iter();
    let Some((fixed, meaning)) = choices.next() else {
        return Err("the file does not parse with spaces in their place either");
    };
    if choices.any(|(_, other)| other != meaning) {
        return Err("the file means different things at different tab widths");
    }
    Ok(fixed)
}

/// Copy `old` to a backup that does not exist yet, then write `new` to `path`.
fn save(path: &Path, old: &str, new: &str) -> io::Result<PathBuf> {
    let backup = back_up(path, old)?;
    std::fs::write(path, new)
        .map_err(|e| io::Error::new(e.kind(), format!("{e}; the original is in {}", backup.display())))?;
    Ok(backup)
}

/// Write `contents` to `<path>.bak`, or `.bak2` and so on if that is taken.
fn back_up(path: &Path, contents: &str) -> io::Result<PathBuf> {
    let mut n = 1;
    loop {
        let mut name = path.as_os_str().to_owned();
        name.push(if n == 1 { ".bak".to_string() } else { format!(".bak{n}") });
        match File::options().write(true).create_new(true).open(&name) {
            Ok(mut file) => {
                file.write_all(contents.as_bytes())?;
                return Ok(name.into());
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tabs and spaces mixed, lined up for 8-column tab stops, with CRLF ends.
    const MIXED: &str = "screens:\r\n    a:\r\n        sections:\r\n            - name: x\r\n              width: 50\r\n              plugin: q\r\n\t    - name: y\r\n\t      width: 60\r\n\t      plugin: p\r\n\t      config:\r\n\t\t style: \"a\tb\"\r\n\t\r\n";

    fn fixed(text: &str) -> Result<String, &'static str> {
        replace(text, Path::new("."))
    }

    #[test]
    fn only_tabs_in_the_indentation_are_found() {
        assert_eq!(lines_with_tabs(MIXED), [7, 8, 9, 10, 11, 12]);
        assert_eq!(lines_with_tabs("a:\n  -\tb: 1\n"), [2], "after a list dash");
        assert!(lines_with_tabs("a:\t1\nb: \"x\ty\"\nc: -1\t# note\t\nd: [-\t]\n").is_empty());
    }

    #[test]
    fn mixed_indentation_is_replaced_at_the_width_that_works() {
        assert!(Config::parse(MIXED, Path::new(".")).is_err());
        let out = fixed(MIXED).unwrap();
        assert!(out.contains("\r\n            - name: y\r\n              width: 60\r\n"), "{out:?}");
        assert!(out.contains("style: \"a\tb\"\r\n"), "a tab inside a value stays");
        assert!(lines_with_tabs(&out).is_empty());
        assert_eq!(out.matches("\r\n").count(), MIXED.matches("\r\n").count());
        let config = Config::parse(&out, Path::new(".")).unwrap();
        assert_eq!(config.screens[0].sections.len(), 2);
    }

    #[test]
    fn indentation_made_only_of_tabs_is_replaced() {
        let text = "screens:\n\ta:\n\t\tsections:\n\t\t\t- name: x\n\t\t\t  width: 50\n\t\t\t  plugin: q\n";
        let out = fixed(text).unwrap();
        assert!(out.contains("\n            - name: x\n              width: 50\n"), "four columns: {out:?}");
    }

    #[test]
    fn a_readable_file_keeps_its_meaning() {
        // Harmless to YAML, but still tabs.
        let comment = "a: 1\n\t# note\n";
        assert_eq!(fixed(comment).unwrap(), "a: 1\n    # note\n");
        // Here the second tab is part of the block's text.
        assert_eq!(fixed("a: |\n  y\n  \tx\n"), Err("that would change a value in the file"));
    }

    #[test]
    fn nothing_is_guessed() {
        // `c` belongs under `b` or beside it, depending on the tab width.
        let unclear = "a:\n    b:\n\tc: 1\n";
        assert_eq!(fixed(unclear), Err("the file means different things at different tab widths"));
        let broken = "a:\n\tb: [\n";
        assert_eq!(fixed(broken), Err("the file does not parse with spaces in their place either"));
    }

    #[test]
    fn line_numbers_are_summarised() {
        assert_eq!(describe(&[3]), "line 3");
        assert_eq!(describe(&[53, 54, 55]), "lines 53 to 55");
        assert_eq!(describe(&[1, 3]), "lines 1, 3");
        assert_eq!(describe(&[1, 3, 5, 7, 9, 11, 13]), "lines 1, 3, 5, 7, 9 and 2 more");
    }

    #[test]
    fn the_file_changes_only_on_yes_and_backups_are_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("nexus-tabs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.yaml");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        std::fs::write(&path, MIXED).unwrap();

        for answer in [Some(false), None] {
            check(&path, |_| answer);
            assert_eq!(read("s.yaml"), MIXED);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no backup without a fix");

        std::fs::write(dir.join("s.yaml.bak"), "keep me").unwrap();
        check(&path, |_| Some(true));
        assert_eq!(read("s.yaml"), fixed(MIXED).unwrap());
        assert_eq!(read("s.yaml.bak"), "keep me");
        assert_eq!(read("s.yaml.bak2"), MIXED);

        // Nothing left to ask about, and a missing file is not our concern.
        check(&path, |_| panic!("asked"));
        check(&dir.join("absent.yaml"), |_| panic!("asked"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
