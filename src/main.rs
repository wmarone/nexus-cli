mod app;
mod cli;
mod config;
mod error;
mod framebuffer;
mod launch;
mod media;
mod platform;
mod player;
mod render;
mod runner;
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

/// `out.bmp` with `-<screen>` added: `out-main.bmp`.
fn screen_dump_path(base: &Path, screen: &str) -> PathBuf {
    let stem = base.file_stem().unwrap_or_default().to_string_lossy();
    let ext = base.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let safe: String = screen.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    base.with_file_name(format!("{stem}-{safe}{ext}"))
}

fn device_error(e: nexus_rs::device::Error<PlatformError>) -> PlatformError {
    match e {
        nexus_rs::device::Error::Transport(e) => e,
        other => PlatformError::Other(format!("{other:?}")),
    }
}

impl<T: nexus_rs::device::Transport<Error = PlatformError>> runner::Device for nexus_rs::device::Nexus<T> {
    type Error = PlatformError;
    fn read_touch(&mut self, timeout_ms: u32) -> Result<Option<nexus_rs::touch::Touch>, PlatformError> {
        nexus_rs::device::Nexus::read_touch(self, timeout_ms).map_err(device_error)
    }
    fn send_frame(&mut self, frame: &[u8]) -> Result<(), PlatformError> {
        nexus_rs::device::Nexus::send_frame(self, frame).map_err(device_error)
    }
}

/// `--config`: load and render everything up front. With `NEXUS_DUMP_BMP`,
/// write one BMP per screen and stop; otherwise run the screens on the
/// device until Ctrl+C.
fn run_config(path: &Path) -> Result<(), PlatformError> {
    let cfg = config::Config::load(path).map_err(|e| PlatformError::Config(e.0))?;
    for w in cfg.warnings() {
        eprintln!("nexus-cli: warning: {w}");
    }
    let mut text = platform::SystemText::new()?;

    if let Some(base) = std::env::var_os("NEXUS_DUMP_BMP").map(PathBuf::from) {
        let background = render::background(&cfg.general)?;
        for s in &cfg.screens {
            let frame = render::render_screen(s, &background, &mut text)?;
            let out = screen_dump_path(&base, &s.name);
            std::fs::write(&out, framebuffer::bmp_from_bgra(&frame))
                .map_err(|e| PlatformError::Other(format!("{}: {e}", out.display())))?;
        }
        return Ok(());
    }

    let mut app = app::App::build(&cfg, &mut text)?;
    platform::install_interrupt_flag(&STOP);
    let mut nexus = platform::open()?;
    runner::run(&mut app, &mut nexus, &STOP, &mut |effect| match effect {
        app::Effect::Run(cmd) => launch::run(&cmd),
        app::Effect::Placeholder(msg) => eprintln!("nexus-cli: {msg}"),
    })
}

fn run(cli: &Cli) -> Result<(), PlatformError> {
    if let Some(path) = &cli.config {
        return run_config(path);
    }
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
