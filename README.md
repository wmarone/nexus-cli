# nexus-cli

A console application for the Corsair iCUE NEXUS display, built on the
[`nexus-rs`](../nexus-rs) library. It needs no Corsair software.

Windows is the supported platform. Linux compiles but is a stub for now.

## Usage

```
nexus-cli --text "Hello, NEXUS"
nexus-cli -t "Hello, NEXUS"
nexus-cli --help
nexus-cli --version
```

The text is rendered once, white on black, centered, in the system UI font at
30 px, and sent to the display. Text that is too long ends in an ellipsis. The
display keeps the last image until it is power cycled or sent something else,
so the program exits as soon as the frame is sent.

Close iCUE first. If it is running it will compete for the display.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 2 | Usage error (from clap) |
| 3 | NEXUS not found |
| 4 | Access denied, I/O error or timeout |
| 5 | Text rendering failed, or unsupported on this platform |

### Development aid

If `NEXUS_DUMP_BMP` is set to a file path, the rendered frame is written there
as a 640x48 BMP and the device is not touched. This is for checking the
rendering without hardware. It is an environment variable, not a CLI argument.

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
  text.rs            TextRasterizer trait and TextStyle
  error.rs           PlatformError and exit codes
  platform/
    mod.rs           selects the backend by target OS
    windows/
      hid.rs         Transport over the Windows HID API
      gdi.rs         TextRasterizer using GDI and the system font
    linux/           placeholder
```

Each platform backend provides two things: `open()`, which returns a
`Nexus<HidTransport>`, and `SystemText`, a `TextRasterizer`. Everything else
is shared.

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

Text is drawn with GDI into a 32-bit top-down DIB, using the face of the
system message font (normally Segoe UI). No fonts are bundled. Anti-aliasing is
grayscale rather than ClearType, which would show colored fringes on the panel.
GDI leaves the alpha channel at zero, so alpha is set to 0xFF afterwards.

## Status

- Unit tests cover the framebuffer, BMP output and CLI parsing. They run on the
  host with no hardware.
- The Windows HID transport and GDI rendering have been cross-compiled but not
  yet run on hardware. Details such as the interface match, the alpha value and
  the font size may need adjusting.

## Notes

- [`sensors.md`](sensors.md): notes on reading system temperatures and fan
  speeds on Windows. Parked for later.
