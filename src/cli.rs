use std::path::PathBuf;

use clap::{ArgGroup, Parser};

/// Control a Corsair iCUE NEXUS display.
#[derive(Parser, Debug)]
#[command(version, about)]
#[command(group(ArgGroup::new("source").required(true).multiple(true).args(["text", "play", "config"])))]
pub struct Cli {
    /// Text to render on the display. With --play, it is drawn over every
    /// frame of the animation.
    #[arg(short, long, value_name = "STRING")]
    pub text: Option<String>,

    /// Play an animation (GIF, APNG or animated WebP; at most 640x48) in a
    /// loop until interrupted with Ctrl+C. A still image is shown once.
    #[arg(short, long, value_name = "FILE")]
    pub play: Option<PathBuf>,

    /// Load screens, sections and plugins from a YAML file. Cannot be
    /// combined with --text or --play.
    #[arg(short, long, value_name = "FILE", conflicts_with_all = ["text", "play"])]
    pub config: Option<PathBuf>,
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
    fn config_alone_only() {
        let c = Cli::try_parse_from(["nexus-cli", "--config", "s.yaml"]).unwrap();
        assert_eq!(c.config, Some(PathBuf::from("s.yaml")));
        assert!(Cli::try_parse_from(["nexus-cli", "-c", "s.yaml", "-t", "x"]).is_err());
        assert!(Cli::try_parse_from(["nexus-cli", "-c", "s.yaml", "-p", "a.gif"]).is_err());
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
