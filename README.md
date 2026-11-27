# nexus-cli

A console application for the Corsair iCUE NEXUS display, built on the
[`nexus-rs`](../nexus-rs) library. It needs no Corsair software.

Windows is the supported platform. Linux compiles but is a stub for now.

## Usage

```
.\nexus-cli.exe --text "Hello, NEXUS"
.\nexus-cli.exe -t "Hello, NEXUS"
.\nexus-cli.exe --play .\spinner.gif
.\nexus-cli.exe -p .\clip.webp
.\nexus-cli.exe --play .\spinner.gif --text "Now playing"
.\nexus-cli.exe --config .\screens.yaml
.\nexus-cli.exe -c .\screens.yaml
.\nexus-cli.exe --help
.\nexus-cli.exe --version
```

One of `--text`, `--play` or `--config` is required. `--text` and `--play` can
be combined. `--config` cannot be combined with either (see
[Config file](#config-file)).

### `--text`

The text is rendered once, white on black, centered, in the system UI font at
30 px, and sent to the display. Text that is too long ends in an ellipsis. The
display keeps the last image until it is power cycled or sent something else,
so the program exits as soon as the frame is sent.

With `--play` as well, the text is drawn over every frame of the animation
instead (see below). The text always covers the whole 640x48 display, not just
the area of a smaller image, and is centered on it.

### `--play`

Plays an animated image, or shows a still one.

| Format | Notes |
|---|---|
| GIF | Frame delays and disposal methods are honored. |
| PNG / APNG | An animated PNG plays as an animation; a plain PNG is a still. |
| WebP | Animated or still, lossy or lossless. |

The format is detected from the file contents, not the extension. Video files
are not supported.

- **Size:** anything larger than 640x48 (in either dimension) is rejected.
  Smaller images are centered on a black background.
- **Transparency** is composited onto black.
- **With `--text`:** the text is rendered once onto a transparent layer and
  blended over each frame before playback starts, so there is no per-frame
  rendering cost while it plays. Anti-aliased edges blend with the animation
  underneath. The text is the same fixed style as without `--play`: white, 30 px.
- **Looping:** an animation repeats until you press Ctrl+C. The program blocks
  while it plays; it does not run in the background. A still image is sent once
  and the program exits.
- **Timing:** each frame is held for the delay in the file. A delay of zero (or,
  for GIF, under 20 ms) is treated as 100 ms, as browsers do. If the device
  cannot take frames as fast as the file asks, frames are skipped so the
  animation keeps its real speed.
- **Ctrl+C** (Windows) finishes the frame being sent before exiting, so the
  display is never left with a half-uploaded image.
- **Limits:** files over 64 MiB or with 2000 or more frames are rejected. All
  frames are decoded into memory first, about 120 KiB each.

Close iCUE first. If it is running it will compete for the display.

### Tabs in a config file

YAML allows only spaces for indentation. If a `--config` file has tabs there,
nexus-cli names the lines and offers to replace them, keeping the original as
`<file>.bak`. It makes no offer if it would have to guess what the file means,
and none if input or messages are redirected.

### Config file

`--config` takes a YAML file describing screens of sections, laid out left to
right in the order written ([`screens.yaml`](screens.yaml) is a sample). Each
screen is a map of section name to section, and names are unique within a
screen. A section is 10 to 640 px
wide and shows an image (`type: image`), a label (`type: textlabel`), a plugin,
or a stack of these.

### Stacks

Images, labels and visuals can share a section, one above the other:

```yaml
cores:
  width: 320
  spacing: just
  stack:
    - plugin: histogram
      source: cpu.core0    # `cpu` is declared in `sources`, as below
      height: 20
    - plugin: histogram
      source: cpu.core1
      height: 20
```

A stack holds up to 4 entries, listed top to bottom. Each needs a `height` of at
least 10 px, and together they use at most 48. Buttons and scroll bars cannot
be stacked. `spacing` places any rows left over:

| `spacing` | Leftover rows go |
|---|---|
| `margin` (default) | half above and half below, the odd one below |
| `just` | between the entries, the odd ones to the lowest gaps |
| `top` | below the entries |
| `bottom` | above the entries |

A label with no `size` shrinks to three quarters of its entry's height, up to
30 px.

### Plugins

With `--config`, native libraries (`.dll` on Windows, `.so` on Linux) are
loaded from a `plugins` folder next to the executable, in order of file name.
The interface is the [`nexus-plugin-api`](../nexus-plugin-api) crate.

A section names a plugin with `plugin:` instead of `type:`. Its `config` block
is for the plugin, and `source` names data sources declared in `sources`.

All buttons and scroll bars are plugins. Build them in
[`nexus-plugins`](../nexus-plugins) and copy the libraries into the `plugins`
folder. A button that runs a program looks like this:

```yaml
notepad:
  width: 160
  plugin: winbuttons
  config:
    target: notepad.exe
    text: Notepad
```

A visual draws data from sources, which are plugins too, declared by name
outside any screen:

```yaml
sources:
  cpu:
    plugin: cpu-load
    update-interval: 1     # seconds, 0.1 to 3600; default 5
screens:
  main:
    graph:
      width: 320
      plugin: histogram
      source: cpu.total  # or `cpu`, or a list
      config:
        style: smooth
```

The application polls each source at once and then every `update-interval`, and
hands the data to every visual that names it. `source: cpu` selects all of a
source's series, and `cpu.total` only one. Sources run whether or not their
visuals are on screen.

A library that cannot be used, a plugin name that is already taken, or a
section or source whose plugin is not available is reported on stderr, and the
application carries on. Affected sections are marked on the display.

Each instance runs on its own thread, so a slow one only keeps its own section,
or the visuals it feeds, waiting.

**Touch:** on a button or scroll bar, reports are held for up to 100 ms. A
finger that moves more than 16 px at flick speed changes screen; anything else
goes to the plugin. Until a plugin has drawn its first picture, its section
behaves like empty space.

**Errors:** a plugin that fails to start, panics or returns a bad picture or bad
data is shut down. After any other error the message shows for 3 seconds and the
plugin carries on, unless drawing or polling fails three times in a row. The
message appears over the plugin's own area, or for a data source over the
visuals that use it. A visual is also shut down if one of its sources is, or if
it names a series that does not exist.

Plugins are trusted code running inside the application. Only install ones you
trust.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 2 | Usage error (from clap) |
| 3 | NEXUS not found |
| 4 | Access denied, I/O error or timeout |
| 5 | Text rendering failed, or unsupported on this platform |
| 6 | Image file unreadable, unsupported, corrupt or too large |

### Development aid

If `NEXUS_DUMP_BMP` is set to a file path, the rendered frame is written there
as a 640x48 BMP and the device is not touched. With `--config` there is one
file per screen, showing each plugin's first picture; with data sources, it
first collects data for 2 seconds. An animation is written
as `name-0000.bmp`, `name-0001.bmp`, and so on, one per frame. This is for
checking the rendering without hardware, and `--play` works this way on any
platform. It is an environment variable, not a CLI argument.

## Building

Native build (Linux, compiles the stub):

```
cargo build
cargo test
```

Cross-compile for Windows from Linux or WSL, using
[cargo-xwin](https://github.com/rust-cross/cargo-xwin):

```
cargo xwin build --release --target x86_64-pc-windows-msvc
```

The executable is `target/x86_64-pc-windows-msvc/release/nexus-cli.exe`. There
are no DLLs or fonts to ship alongside it.

## How it works

```
src/
  main.rs            parse args, render, open the device, send one frame
  cli.rs             argument definitions (clap)
  framebuffer.rs     640x48 BGRA buffer, plus BMP output
  media.rs           GIF / APNG / WebP decoding into 640x48 frames (pure Rust)
  player.rs          paces frames by their delays, loops, honors the stop flag
  text.rs            TextRasterizer trait, TextStyle and the TextLayer overlay
  tabs.rs            finds tabs in a config file and offers to replace them
  plugins.rs         loads plugin libraries and keeps the registry
  instance.rs        one thread per plugin instance: calls, pictures, failures
  instance/source.rs data sources: polling, and routing data to visuals
  host.rs            services for plugins: text rendering, render requests
  error.rs           PlatformError and exit codes
  platform/
    mod.rs           selects the backend by target OS
    windows/
      hid.rs         Transport over the Windows HID API
      gdi.rs         TextRasterizer using GDI and the system font
      dwrite.rs      DirectWrite renderer (color emoji); GDI is the fallback
      console.rs     Ctrl+C handling
    linux/           placeholder
```

Each platform backend provides three things: `open()`, which returns a
`Nexus<HidTransport>`, `SystemText`, a `TextRasterizer` that renders text onto
a transparent layer, and
`install_interrupt_flag()`. Everything else, including all image decoding, is
shared.

### Image decoding

Decoding uses the `gif`, `png` and `image-webp` crates, so it needs no OS
facilities and behaves the same on every platform. Each source frame is
composited onto a canvas of the image's own size (applying GIF/APNG disposal
and blend rules), then centered on a 640x48 black frame in the device's BGRA
order.

### Windows transport

The NEXUS is a HID device, so the app uses the Windows HID class driver. No
driver replacement (Zadig, WinUSB) is needed, and nothing needs admin rights to
install.

- The device is found by enumerating HID interfaces for VID `1B1C` and PID
  `1B8E`. The display interface is the one whose HID caps show 512-byte input
  and 1024-byte output reports.
- Image packets go out with `WriteFile`, touch reports come in with `ReadFile`
  (overlapped, so reads can time out), and commands use `HidD_SetFeature`.
  `ReadFeature` uses `HidD_GetFeature`.

### Text rendering

Text is rendered onto a transparent 640x48 layer (premultiplied-alpha BGRA)
using the face of the system message font (normally Segoe UI). No fonts are
bundled. The layer is then composited over the frame or frames being shown.

- **DirectWrite + Direct2D** is the primary renderer. It draws color emoji and
  uses grayscale anti-aliasing, since ClearType's colored fringes would look
  wrong on the panel.
- **GDI** is the fallback if DirectWrite fails. It is monochrome: text is drawn
  white on black and the intensity becomes the alpha, tinted with the
  foreground color.

## Status

- Unit tests cover the framebuffer, BMP output, CLI parsing, the decoders (GIF,
  APNG and WebP frames, delays, disposal, transparency, size limits, corrupt
  input) and the player's pacing. They run on the host with no hardware. The
  animated WebP test uses a hand-assembled container, since the encoder crate
  only writes stills.
- The Windows HID transport, text rendering and Ctrl+C handling have been
  cross-compiled but not yet run on hardware. The real frame rate
  the device accepts (each frame is 121 USB writes) is also unknown, so animation speed is
  unmeasured. Details such as the interface match, the alpha value and
  the font size may need adjusting.

## Notes

- [`sensors.md`](sensors.md): notes on reading system temperatures and fan
  speeds on Windows. Parked for later.
