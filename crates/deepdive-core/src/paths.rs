use std::path::{Component, Path};

use unicode_normalization::UnicodeNormalization;

/// Normalizes a root path: absolute (no symlink resolution, works offline),
/// without trailing separator (except drive/filesystem roots), uppercase
/// drive letter on Windows. UNC paths are left as they are.
pub fn normalize_root(p: &Path) -> anyhow::Result<String> {
    let abs = std::path::absolute(p)?;
    let mut s = abs.to_string_lossy().into_owned();
    let is_unc = s.starts_with("\\\\") || s.starts_with("//");
    // Strip trailing separators, but keep a drive root ("C:\") or "/".
    while s.len() > 1 && (s.ends_with('\\') || s.ends_with('/')) {
        let rest = &s[..s.len() - 1];
        if rest.ends_with(':') && !is_unc {
            break;
        }
        s.truncate(s.len() - 1);
    }
    if cfg!(windows) && !is_unc {
        let b = s.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_lowercase() {
            s[..1].make_ascii_uppercase();
        }
    }
    Ok(s)
}

/// Reads `<config_dir>/machine-id` (a UUID). If the file is missing or does not hold a UUID, a new v4 UUID is
/// generated, the folder is created and the file is written. Only ever writes into `config_dir`.
pub fn machine_id(config_dir: &Path) -> anyhow::Result<String> {
    let file = config_dir.join("machine-id");
    if let Ok(text) = std::fs::read_to_string(&file)
        && let Ok(id) = uuid::Uuid::parse_str(text.trim())
    {
        return Ok(id.to_string());
    }
    let id = uuid::Uuid::new_v4().to_string();
    std::fs::create_dir_all(config_dir)?;
    std::fs::write(&file, &id)?;
    Ok(id)
}

/// Path of `file` relative to `root`, with `/` separators. `None` if `file`
/// is not below `root`.
pub fn rel_path_of(root: &Path, file: &Path) -> Option<String> {
    let rel = file.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    Some(parts.join("/"))
}

/// Whether two file names denote the same entry on this platform's usual filesystems: case-insensitive on Windows,
/// case- and normalization-insensitive (NFC/NFD) on macOS, exact elsewhere.
fn same_name(a: &str, b: &str) -> bool {
    if cfg!(target_os = "macos") {
        nfc(a).to_lowercase() == nfc(b).to_lowercase()
    } else if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// Spells `rel` (a `/`-separated path below the directory `base`) the way the filesystem does, component by
/// component, so it matches the rel paths the scanner produces. An exact match wins; otherwise the single entry
/// with the same name per `same_name` is used. From the first component that cannot be resolved (folder not
/// reachable, no or ambiguous match) on, the given spelling is kept.
pub fn on_disk_spelling(base: &Path, rel: &str) -> String {
    let mut cur = base.to_path_buf();
    let mut resolving = true;
    let mut out: Vec<String> = Vec::new();
    for comp in rel.split('/').filter(|c| !c.is_empty()) {
        let mut chosen = comp.to_string();
        if resolving {
            let names: Vec<String> = match std::fs::read_dir(&cur) {
                Ok(rd) => rd
                    .filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .filter(|n| same_name(n, comp))
                    .collect(),
                Err(_) => Vec::new(),
            };
            match names.as_slice() {
                _ if names.iter().any(|n| n == comp) => {}
                [one] => chosen = one.clone(),
                _ => resolving = false,
            }
        }
        cur.push(&chosen);
        out.push(chosen);
    }
    out.join("/")
}

/// Unicode NFC normalization.
pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn rel_path_uses_forward_slashes() {
        let root = Path::new("base");
        let f = root.join("2024").join("Rom").join("a.jpg");
        assert_eq!(rel_path_of(root, &f).as_deref(), Some("2024/Rom/a.jpg"));
    }
    #[test]
    fn rel_path_outside_root_is_none() {
        assert_eq!(rel_path_of(Path::new("a/b"), Path::new("a/c/x.jpg")), None);
    }
    #[test]
    fn normalize_strips_trailing_separator() {
        let d = tempfile::tempdir().unwrap();
        let with = format!("{}{}", d.path().display(), std::path::MAIN_SEPARATOR);
        assert_eq!(
            normalize_root(Path::new(&with)).unwrap(),
            normalize_root(d.path()).unwrap()
        );
    }
    #[cfg(windows)]
    #[test]
    fn normalize_uppercases_drive_letter() {
        assert!(normalize_root(Path::new(r"c:\Windows")).unwrap().starts_with(r"C:\"));
    }
    #[test]
    fn on_disk_spelling_resolves_existing_components_only() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("Abc").join("Def")).unwrap();
        assert_eq!(on_disk_spelling(d.path(), "Abc/Def/missing/x"), "Abc/Def/missing/x");
        assert_eq!(on_disk_spelling(d.path(), ""), "");
        assert_eq!(on_disk_spelling(&d.path().join("nope"), "abc"), "abc");
        let expect = if cfg!(any(windows, target_os = "macos")) {
            "Abc/Def/missing"
        } else {
            "abc/DEF/missing"
        };
        assert_eq!(on_disk_spelling(d.path(), "abc/DEF/missing"), expect);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn on_disk_spelling_matches_nfc_against_nfd() {
        let d = tempfile::tempdir().unwrap();
        let nfd = "Mu\u{308}ller";
        std::fs::create_dir(d.path().join(nfd)).unwrap();
        let on_disk = std::fs::read_dir(d.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name();
        assert_eq!(
            on_disk_spelling(d.path(), "M\u{fc}ller/x"),
            format!("{}/x", on_disk.to_str().unwrap())
        );
    }

    #[test]
    fn machine_id_is_created_once_and_stable() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("new").join("deepdive");
        let a = machine_id(&cfg).unwrap();
        assert!(uuid::Uuid::parse_str(&a).is_ok(), "{a}");
        assert!(cfg.join("machine-id").is_file());
        assert_eq!(machine_id(&cfg).unwrap(), a);
    }

    #[test]
    fn machine_id_regenerates_garbage() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("machine-id"), "nicht-uuid").unwrap();
        let id = machine_id(d.path()).unwrap();
        assert!(uuid::Uuid::parse_str(&id).is_ok(), "{id}");
        assert_eq!(machine_id(d.path()).unwrap(), id);
    }

    #[test]
    fn nfc_composes() {
        assert_eq!(nfc("Mu\u{308}ller"), "Müller");
    }
}
