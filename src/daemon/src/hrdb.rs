//! Heart-rate history store — **slimmed to an in-memory no-op stub**.
//!
//! The AirPods Pro 3 heart-rate SQLite database (`rusqlite` bundled) was the only
//! reason the daemon linked SQLite. That dependency is removed: the daemon no
//! longer persists heart-rate history (an optional Pro-3 feature) and this module
//! keeps the same tiny surface so `main.rs` is unchanged — `open`, `sample`,
//! `end_session` all exist but do nothing. Live BPM in the Snapshot still works
//! (decoded in `hr.rs`); only the on-disk history is dropped.

/// In-memory (empty) heart-rate history handle. Cheap to clone into `Ctx`.
#[derive(Clone)]
pub struct HrDb;

impl HrDb {
    /// Previously opened `%LOCALAPPDATA%\Sorapods\heart-rate.sqlite3`. Now a no-op.
    pub fn open(_log: fn(&str)) -> HrDb {
        HrDb
    }

    /// Record one validated reading (dropped — no persistence).
    pub fn sample(&self, _device: u64, _s: crate::hr::HrSample) {}

    /// Close the open session (nothing to close).
    pub fn end_session(&self) {}
}
