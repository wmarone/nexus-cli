use std::path::PathBuf;

use clap::{ArgGroup, Parser};

/// Control a Corsair iCUE NEXUS display.
#[derive(Parser, Debug)]
#[command(version, about)]
#[command(group(ArgGroup::new("source").required(true).multiple(true).args(["text", "play"])))]
pub struct Cli {
    /// Text to render on the display. With --play, it is drawn over every
    /// frame of the animation.
    #[arg(short, long, value_name = "STRING")]
    pub text: Option<String>,

    /// Play an animation (GIF, APNG or animated WebP; at most 640x48) in a
    /// loop until interrupted with Ctrl+C. A still image is shown once.
    #[arg(short, long, value_name = "FILE")]
    pub play: Option<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text() {
        let c = Cli::try_parse_from(["nexus-cli", "--text", "hi there"]).unwrap();
        assert_eq!(c.text.as_deref(), Some("hi there"));
        let c = Cli::try_parse_from(["nexus-cli", "-t", "x"]).unwrap();
        assert_eq!(c.text.as_deref(), Some("x"));
    }

    #[test]
    fn parses_play() {
        let c = Cli::try_parse_from(["nexus-cli", "--play", "a.gif"]).unwrap();
        assert_eq!(c.play, Some(PathBuf::from("a.gif")));
        assert!(c.text.is_none());
    }

    #[test]
    fn one_source_required() {
        assert!(Cli::try_parse_from(["nexus-cli"]).is_err());
    }

    #[test]
    fn text_and_play_combine() {
        let c = Cli::try_parse_from(["nexus-cli", "-t", "x", "-p", "a.gif"]).unwrap();
        assert_eq!(c.text.as_deref(), Some("x"));
        assert_eq!(c.play, Some(PathBuf::from("a.gif")));
    }
}
