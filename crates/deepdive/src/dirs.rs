//! Where deepdive keeps its files: config in the config dir, index and log in the data dir.

use std::path::{Path, PathBuf};

use anyhow::Context;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirs {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub config_file: PathBuf,
}

impl Dirs {
    /// The per-user directories of the operating system (`ProjectDirs` for "deepdive").
    pub fn resolve() -> anyhow::Result<Dirs> {
        let pd = directories::ProjectDirs::from("", "", "deepdive").context("no home directory found")?;
        Ok(Dirs::from_parts(
            pd.config_dir().to_path_buf(),
            pd.data_dir().to_path_buf(),
        ))
    }

    /// Both directories below `base` (for tests).
    pub fn in_dir(base: &Path) -> Dirs {
        Dirs::from_parts(base.join("config"), base.join("data"))
    }

    fn from_parts(config_dir: PathBuf, data_dir: PathBuf) -> Dirs {
        let config_file = config_dir.join("config.json");
        Dirs {
            config_dir,
            data_dir,
            config_file,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirs_in_dir_layout() {
        let d = Dirs::in_dir(std::path::Path::new("/base"));
        assert_ne!(d.config_dir, d.data_dir);
        assert_eq!(d.config_file.parent().unwrap(), d.config_dir);
        assert_eq!(d.config_file.file_name().unwrap(), "config.json");
        assert!(!d.data_dir.starts_with(&d.config_dir));
    }
}
