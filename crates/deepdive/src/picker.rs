//! File and folder dialogs behind a trait, so that tests (and the UI thread) never open a native dialog.

use std::path::{Path, PathBuf};

/// Asks the user for a folder or a file. Both calls block until the dialog is closed, so callers run them on their
/// own thread. `None` means cancelled.
pub trait FolderPicker: Send + Sync {
    fn pick_folder(&self) -> Option<PathBuf>;
    fn pick_file(&self) -> Option<PathBuf>;
}

/// The native dialogs of the operating system.
pub struct RfdPicker;

impl FolderPicker for RfdPicker {
    fn pick_folder(&self) -> Option<PathBuf> {
        rfd::FileDialog::new().pick_folder()
    }

    fn pick_file(&self) -> Option<PathBuf> {
        rfd::FileDialog::new().pick_file()
    }
}

/// Answers with fixed paths; for tests.
#[derive(Default)]
pub struct FixedPicker {
    pub folder: Option<PathBuf>,
    pub file: Option<PathBuf>,
}

impl FixedPicker {
    pub fn folder(path: &Path) -> FixedPicker {
        FixedPicker {
            folder: Some(path.to_path_buf()),
            file: None,
        }
    }

    pub fn file(path: &Path) -> FixedPicker {
        FixedPicker {
            folder: None,
            file: Some(path.to_path_buf()),
        }
    }
}

impl FolderPicker for FixedPicker {
    fn pick_folder(&self) -> Option<PathBuf> {
        self.folder.clone()
    }

    fn pick_file(&self) -> Option<PathBuf> {
        self.file.clone()
    }
}
