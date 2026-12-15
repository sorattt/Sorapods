//! Hi-res mic AAC-ELD decoder — **removed** along with the FFmpeg C dependency
//! (`build.rs`, `eld_shim.c`, `vendor/ffmpeg`, the `cc` build dependency).
//!
//! Pure-Rust stub: the AirPods Pro 1 (H1) does not expose the AAP 0x58 stereo-mic
//! uplink, and the `SorapodsMic.sys` virtual microphone is gone, so there is no
//! hi-res uplink to decode. `Decoder::new()` still returns a decoder (so the
//! receive loop's `decoder.is_none()` bookkeeping runs unchanged), but `decode`
//! always yields no PCM. No FFmpeg, no C shim, no linking.

pub struct Decoder;

impl Decoder {
    pub fn new() -> Option<Decoder> {
        Some(Decoder)
    }

    /// Pure-Rust no-op: no AAC-ELD decoding without FFmpeg. Always empty.
    pub fn decode(&mut self, _au: &[u8]) -> &[i16] {
        &[]
    }
}
