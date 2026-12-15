//! Writer for the virtual microphone — **safe stub**, the `SorapodsMic.sys` kernel
//! virtual-mic driver is no longer used.
//!
//! The old implementation opened the driver control device `\\.\SorapodsMic` and
//! pushed PCM through `DeviceIoControl`. With the kernel driver gone there is no
//! such device: every method here is a harmless no-op and `is_open()` always
//! returns `false`, so `Snapshot.mic_available` reports `false` and the UI greys
//! out the mic controls.

/// Which mic driver is loaded — always none now (kept for the startup log).
pub fn driver_kind() -> &'static str {
    "none (kernel virtual-mic driver removed)"
}

/// Self-healing holder retained only for API compatibility. Never opens anything.
pub struct MicPipeCell;

impl MicPipeCell {
    pub fn new() -> MicPipeCell {
        MicPipeCell
    }

    /// Always false: no virtual-mic device exists.
    pub fn is_open(&self) -> bool {
        false
    }

    /// No-op: drop the samples.
    pub fn write(&self, _samples: &[i16]) {}

    /// No capture-activity counter exists — always 0.
    pub fn status(&self) -> i32 {
        0
    }
}
