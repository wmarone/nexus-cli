use clap::Parser;

/// Control a Corsair iCUE NEXUS display.
#[derive(Parser, Debug)]
#[command(version, about)]
pub struct Cli {
    /// Text to render on the display.
    #[arg(short, long, value_name = "STRING")]
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text() {
        let c = Cli::try_parse_from(["nexus-tool", "--text", "hi there"]).unwrap();
        assert_eq!(c.text, "hi there");
        let c = Cli::try_parse_from(["nexus-tool", "-t", "x"]).unwrap();
        assert_eq!(c.text, "x");
    }

    #[test]
    fn text_required() {
        assert!(Cli::try_parse_from(["nexus-tool"]).is_err());
    }
}
