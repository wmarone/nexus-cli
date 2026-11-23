mod cli;
mod error;
mod framebuffer;
mod media;
mod platform;
mod player;
mod text;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use clap::Parser;

use cli::Cli;
use error::PlatformError;
use framebuffer::Framebuffer;
use media::Animation;
use text::{TextRasterizer, TextStyle};

/// Set by Ctrl+C so the player can finish the frame it is sending.
static STOP: AtomicBool = AtomicBool::new(false);

/// The animation to show: the `--play` file (or a blank display), with the
/// `--text` layer, if any, composited over every frame.
fn build_animation(cli: &Cli) -> Result<Animation, PlatformError> {
    let style = TextStyle::default();
    let mut anim = match &cli.play {
        Some(path) => media::load(path)?,
        None => Animation::still(Framebuffer::new(style.bg).as_bytes().to_vec()),
    };
    if let Some(text) = &cli.text {
        let layer = platform::SystemText::new()?.draw(text, &style)?;
        anim.overlay(&layer);
    }
    Ok(anim)
}

/// `out.bmp` for one frame, `out-0000.bmp`, `out-0001.bmp`, ... for several.
fn dump_path(base: &Path, index: usize, total: usize) -> PathBuf {
    if total == 1 {
        return base.to_path_buf();
    }
    let stem = base.file_stem().unwrap_or_default().to_string_lossy();
    let ext = base.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    base.with_file_name(format!("{stem}-{index:04}{ext}"))
}

fn run(cli: &Cli) -> Result<(), PlatformError> {
    let anim = build_animation(cli)?;

    // Development aid: write the frame(s) to BMP files instead of using the device.
    if let Some(path) = std::env::var_os("NEXUS_DUMP_BMP") {
        let base = PathBuf::from(path);
        for (i, f) in anim.frames.iter().enumerate() {
            std::fs::write(dump_path(&base, i, anim.frames.len()), framebuffer::bmp_from_bgra(&f.bgra))
                .map_err(|e| PlatformError::Other(e.to_string()))?;
        }
        return Ok(());
    }

    platform::install_interrupt_flag(&STOP);
    let mut nexus = platform::open()?;
    player::play(&anim, &STOP, |frame| {
        nexus.send_frame(frame).map_err(|e| match e {
            nexus_rs::device::Error::Transport(e) => e,
            other => PlatformError::Other(format!("{other:?}")),
        })
    })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nexus-cli: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}
