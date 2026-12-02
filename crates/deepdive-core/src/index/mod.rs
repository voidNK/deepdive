//! Indexing pipeline: phase 1 (scan), phase 2 (metadata) and phase 3 (thumbnails).

pub mod pipeline;
pub mod scan;
pub mod thumbs;

use crossbeam_channel::Sender;

pub use pipeline::{IndexJob, Progress, reset_interrupted, run_index};
pub use scan::{ScanOptions, ScanReport, scan_root};
pub use thumbs::{THUMB_BATCH, ThumbJob, ThumbStats, run_thumbs};

/// Non-blocking progress report; the event is dropped if the receiver lags.
pub(crate) fn emit(progress: &Sender<Progress>, p: Progress) {
    let _ = progress.try_send(p);
}

/// Text of a caught panic payload.
pub(crate) fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_string())
}

/// True if the root directory itself cannot be listed any more (share unmounted, NAS offline).
pub(crate) fn root_gone(root_path: &str) -> bool {
    std::fs::read_dir(root_path).is_err()
}
