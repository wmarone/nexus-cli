use std::fmt;

// Some variants are only constructed by one platform's code.
#[allow(dead_code)]
#[derive(Debug)]
pub enum PlatformError {
    DeviceNotFound,
    AccessDenied,
    /// Win32 / OS error code with the failing operation.
    Io { op: &'static str, code: u32 },
    Timeout(&'static str),
    Font(String),
    Unsupported(&'static str),
    /// Unreadable, unsupported or oversized image/animation file.
    Media(String),
    /// Invalid or unreadable `--config` file.
    Config(String),
    Other(String),
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeviceNotFound => write!(f, "Corsair iCUE NEXUS not found (is it connected?)"),
            Self::AccessDenied => write!(f, "access to the NEXUS was denied"),
            Self::Io { op, code } => write!(f, "{op} failed (OS error {code})"),
            Self::Timeout(op) => write!(f, "{op} timed out"),
            Self::Font(m) => write!(f, "text rendering failed: {m}"),
            Self::Unsupported(m) => write!(f, "not supported on this platform yet: {m}"),
            Self::Media(m) => write!(f, "{m}"),
            Self::Config(m) => write!(f, "config: {m}"),
            Self::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for PlatformError {}

impl PlatformError {
    /// Process exit code.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::DeviceNotFound => 3,
            Self::AccessDenied | Self::Io { .. } | Self::Timeout(_) | Self::Other(_) => 4,
            Self::Font(_) | Self::Unsupported(_) => 5,
            Self::Media(_) => 6,
            Self::Config(_) => 7,
        }
    }
}
