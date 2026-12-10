//! Explicit device selection.
//!
//! The miner never infers a device from the host: `Cpu` requests the CPU
//! backend, `Gpu` requests GPU only, and `Auto` requests CPU|GPU. The scorer
//! library validates the request against `glyph_scorer_capabilities()` and
//! fails closed when a requested device is absent, so an operator asking for
//! GPU on a CPU-only build gets a typed `scorer.backend_unavailable` error
//! instead of silently scored CPU work.

use std::fmt;

/// Matches `GLYPH_SCORER_BACKEND_CPU` in the scorer C ABI.
pub const SCORER_BACKEND_CPU: u32 = 1;
/// Matches `GLYPH_SCORER_BACKEND_GPU` in the scorer C ABI.
pub const SCORER_BACKEND_GPU: u32 = 2;
/// The union of every known device bit.
pub const SCORER_BACKEND_ALL: u32 = SCORER_BACKEND_CPU | SCORER_BACKEND_GPU;

/// Configured device mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Device {
    Cpu,
    Gpu,
    Auto,
}

impl Device {
    pub const ALL: [Device; 3] = [Device::Cpu, Device::Gpu, Device::Auto];

    /// Parses a configuration value. Only the exact lowercase names are valid.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "cpu" => Some(Device::Cpu),
            "gpu" => Some(Device::Gpu),
            "auto" => Some(Device::Auto),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Device::Cpu => "cpu",
            Device::Gpu => "gpu",
            Device::Auto => "auto",
        }
    }

    /// The device mask requested for this mode.
    pub const fn request_mask(self) -> u32 {
        match self {
            Device::Cpu => SCORER_BACKEND_CPU,
            Device::Gpu => SCORER_BACKEND_GPU,
            Device::Auto => SCORER_BACKEND_ALL,
        }
    }
}

impl fmt::Display for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
