mod cli;
mod error;
mod framebuffer;
mod platform;
mod text;

use std::process::ExitCode;

use clap::Parser;

use cli::Cli;
use error::PlatformError;
use framebuffer::Framebuffer;
use text::{TextRasterizer, TextStyle};

fn run(cli: &Cli) -> Result<(), PlatformError> {
    let style = TextStyle::default();
    let mut fb = Framebuffer::new(style.bg);
    platform::SystemText::new()?.draw(&cli.text, &style, &mut fb)?;

    // Development aid: write the frame to a BMP instead of using the device.
    if let Some(path) = std::env::var_os("NEXUS_DUMP_BMP") {
        return std::fs::write(&path, fb.to_bmp()).map_err(|e| PlatformError::Other(e.to_string()));
    }

    let mut nexus = platform::open()?;
    nexus
        .send_frame(fb.as_bytes())
        .map_err(|e| match e {
            nexus_rs::device::Error::Transport(e) => e,
            other => PlatformError::Other(format!("{other:?}")),
        })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nexus-tool: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}
