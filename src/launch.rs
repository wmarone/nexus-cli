//! The button `run` action: start a program and forget about it.
//!
//! Once launched, the program is not tracked: its output is discarded, its
//! exit status is ignored, and it is not stopped when nexus-cli exits.

use std::process::{Command, Stdio};

/// Split a command line into program and arguments. Whitespace separates
/// words, double quotes group (and are removed), and there are no escapes, so
/// Windows paths keep their backslashes: `"C:\Program Files\a.exe" -x`.
pub fn split_command(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            c if c.is_whitespace() && !quoted => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

/// Start `line`. Failure to start is reported on stderr and otherwise
/// ignored.
pub fn run(line: &str) {
    let words = split_command(line);
    let Some((program, args)) = words.split_first() else {
        eprintln!("nexus-cli: run: empty command");
        return;
    };
    match Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(mut child) => {
            // Reap it when it exits (avoids zombies on Unix); nothing else.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("nexus-cli: run: cannot start '{program}': {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_words_and_quotes() {
        assert_eq!(split_command("notepad.exe a.txt"), ["notepad.exe", "a.txt"]);
        assert_eq!(split_command("  a   b  "), ["a", "b"]);
        assert_eq!(
            split_command(r#""C:\Program Files\x\a.exe" -f "my file.txt" z"#),
            [r"C:\Program Files\x\a.exe", "-f", "my file.txt", "z"]
        );
        assert_eq!(split_command(r#"a "" b"#), ["a", "", "b"]);
        assert!(split_command("   ").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn runs_a_program_without_waiting() {
        let marker = std::env::temp_dir().join(format!("nexus-launch-{}", std::process::id()));
        run(&format!("touch {}", marker.display()));
        for _ in 0..100 {
            if marker.exists() {
                std::fs::remove_file(&marker).unwrap();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("program did not run");
    }
}
