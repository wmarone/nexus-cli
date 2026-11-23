//! Placeholder: Linux support (hidraw + system fonts) comes later.

use crate::error::PlatformError;
use crate::text::{TextLayer, TextRasterizer, TextStyle};
use nexus_rs::device::{FEATURE_REPORT_BYTES, Nexus, Transport};
use nexus_rs::protocol::IMAGE_PACKET_BYTES;
use nexus_rs::touch::TOUCH_PACKET_BYTES;

pub struct HidTransport;

impl Transport for HidTransport {
    type Error = PlatformError;
    fn write_image(&mut self, _: &[u8; IMAGE_PACKET_BYTES], _: u32) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("Linux transport"))
    }
    fn read_touch(&mut self, _: &mut [u8; TOUCH_PACKET_BYTES], _: u32) -> Result<Option<usize>, PlatformError> {
        Err(PlatformError::Unsupported("Linux transport"))
    }
    fn set_feature(&mut self, _: &[u8; FEATURE_REPORT_BYTES], _: u32) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("Linux transport"))
    }
}

pub fn open() -> Result<Nexus<HidTransport>, PlatformError> {
    Err(PlatformError::Unsupported("Linux transport"))
}

pub struct SystemText;

impl SystemText {
    pub fn new() -> Result<Self, PlatformError> {
        Ok(Self)
    }
}

impl TextRasterizer for SystemText {
    fn draw(&mut self, _: &str, _: &TextStyle) -> Result<TextLayer, PlatformError> {
        Err(PlatformError::Unsupported("Linux text rendering"))
    }
}

/// Make Ctrl+C set `flag` instead of killing the process mid-frame.
/// Not implemented yet: the default handler terminates the process.
pub fn install_interrupt_flag(_flag: &'static std::sync::atomic::AtomicBool) {}
