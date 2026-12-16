use std::{fmt, io, str::FromStr};

use thiserror::Error;

use crate::sys;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Shared,
    Mutable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Backend {
    Clonefile,
    Reflink,
    Hardlink,
    Copy,
}

impl Backend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clonefile => "clonefile",
            Self::Reflink => "reflink",
            Self::Hardlink => "hardlink",
            Self::Copy => "copy",
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "unknown materialization backend `{value}` (expected clonefile, reflink, hardlink, or copy)"
)]
pub struct ParseBackendError {
    pub value: String,
}

impl FromStr for Backend {
    type Err = ParseBackendError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "clonefile" => Ok(Self::Clonefile),
            "reflink" => Ok(Self::Reflink),
            "hardlink" => Ok(Self::Hardlink),
            "copy" => Ok(Self::Copy),
            _ => Err(ParseBackendError {
                value: s.to_owned(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DevicePair {
    pub src_dev: u64,
    pub dst_dev: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FallbackReason {
    CrossDevice {
        src_dev: u64,
        dst_dev: u64,
    },
    UnsupportedFilesystem {
        raw_os_error: Option<i32>,
        message: String,
    },
    UnsupportedPlatform,
}

impl fmt::Display for FallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CrossDevice { src_dev, dst_dev } => {
                write!(
                    f,
                    "cross-device operation (EXDEV: src_dev={src_dev}, dst_dev={dst_dev})"
                )
            }
            Self::UnsupportedFilesystem {
                raw_os_error: Some(code),
                message,
            } => write!(
                f,
                "filesystem does not support CoW clone (errno {code}: {message})"
            ),
            Self::UnsupportedFilesystem {
                raw_os_error: None,
                message,
            } => write!(f, "filesystem does not support CoW clone ({message})"),
            Self::UnsupportedPlatform => {
                write!(f, "platform has no native CoW clone backend")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub src_dev: u64,
    pub dst_dev: u64,
    pub same_device: bool,
    pub clone_supported: bool,
    pub hardlink_supported: bool,
    pub shared_backend: Backend,
    pub mutable_backend: Backend,
    pub fallback_reason: Option<FallbackReason>,
}

pub(crate) fn classify_fallback(pair: DevicePair, err: &io::Error) -> FallbackReason {
    if sys::is_cross_device_error(err) || pair.src_dev != pair.dst_dev {
        FallbackReason::CrossDevice {
            src_dev: pair.src_dev,
            dst_dev: pair.dst_dev,
        }
    } else {
        FallbackReason::UnsupportedFilesystem {
            raw_os_error: err.raw_os_error(),
            message: err.to_string(),
        }
    }
}
