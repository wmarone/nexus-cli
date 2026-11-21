//! OS-specific backends. Each exports `open()` (a ready `Nexus`) and
//! `SystemText` (a `TextRasterizer` using OS fonts).

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(windows))]
mod linux;
#[cfg(not(windows))]
pub use linux::*;
