mod app;
mod cli;
mod config;
mod error;
mod framebuffer;
mod host;
mod instance;
mod media;
mod platform;
mod player;
mod plugins;
mod render;
mod runner;
mod tabs;
mod text;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::Parser;

use cli::Cli;
use error::PlatformError;
use framebuffer::Framebuffer;
use media::Animation;
use text::{TextRasterizer, TextStyle};

/// How long `NEXUS_DUMP_BMP` waits for plugins to draw. With data sources it
/// waits this long in any case, so that visuals have something to show.
const DUMP_WAIT: Duration = Duration::from_secs(2);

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

/// Load the plugin libraries, report what loaded and what did not, and return
/// the registry and the parts of the config that cannot work.
fn load_plugins(cfg: &config::Config) -> (plugins::Registry, Vec<plugins::Flag>) {
    let registry = plugins::Registry::beside_executable();
    for p in registry.plugins() {
        let [_, a, b, c] = p.version;
        let kind = plugins::kind_name(p.kind);
        eprintln!("nexus-cli: loaded {kind} '{}' from {} {a}.{b}.{c}", p.name, p.library);
    }
    for problem in registry.problems() {
        eprintln!("nexus-cli: warning: plugin library {problem}");
    }
    let flags = registry.check(cfg);
    for flag in &flags {
        eprintln!("nexus-cli: warning: {flag}");
    }
    (registry, flags)
}

/// `--config`: load the config and plugins and render what the application
/// draws itself. With `NEXUS_DUMP_BMP`, write one BMP per screen, with each
/// plugin's first picture, and stop; otherwise run the screens on the device
/// until Ctrl+C.
fn run_config(path: &Path) -> Result<(), PlatformError> {
    tabs::check(path, tabs::ask_terminal);
    let cfg = config::Config::load(path).map_err(|e| PlatformError::Config(e.0))?;
    let (registry, flags) = load_plugins(&cfg);
    let mut text = platform::SystemText::new()?;
    let mut app = app::App::build(&cfg, &flags, &mut text)?;

    // Plugins resolve relative paths against the config file's folder.
    let full = std::path::absolute(path).map_err(|e| PlatformError::Config(format!("{}: {e}", path.display())))?;
    let base_dir = full.parent().unwrap_or(&full);
    let plugin_text = host::TextService::start(platform::SystemText::new)
        .map_err(|e| PlatformError::Other(format!("cannot start the text thread: {e}")))?;
    let start = || instance::Instances::start(&cfg, &registry, &flags, base_dir, &plugin_text);

    if let Some(base) = std::env::var_os("NEXUS_DUMP_BMP").map(PathBuf::from) {
        let mut instances = start();
        if instances.has_sources() {
            std::thread::sleep(DUMP_WAIT);
        } else {
            instances.wait_until_drawn(DUMP_WAIT);
        }
        instances.deliver(&mut app);
        instances.shutdown();
        for (i, s) in cfg.screens.iter().enumerate() {
            let out = screen_dump_path(&base, &s.name);
            std::fs::write(&out, framebuffer::bmp_from_bgra(app.screen(i)))
                .map_err(|e| PlatformError::Other(format!("{}: {e}", out.display())))?;
        }
        return Ok(());
    }

    platform::install_interrupt_flag(&STOP);
    // The device first, so that no plugin starts if there is nowhere to draw.
    let mut nexus = platform::open()?;
    let mut instances = start();
    let result = runner::run(&mut app, &mut nexus, &STOP, &mut instances);
    instances.shutdown();
    result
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
