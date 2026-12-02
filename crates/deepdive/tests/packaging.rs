//! The installer scripts, the release workflow and the release profile (text checks; CI builds the real thing).

use std::path::PathBuf;

fn root_file(path: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(path);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{} is readable: {e}", p.display()))
}

#[test]
fn release_names_match_updater() {
    let release = root_file(".github/workflows/release.yml");
    // Archive: deepdive-v<version>-<platform>.zip|.tar.gz, the tag is `v<version>`.
    assert!(release.contains("deepdive-$GITHUB_REF_NAME-${{ matrix.name }}"));
    assert!(release.contains("dist/$name.tar.gz"));
    assert!(release.contains("dist\\$name.zip"));
    for platform in ["windows-x86_64", "linux-x86_64", "macos-arm64", "macos-x86_64"] {
        assert!(
            release.contains(&format!("name: {platform}")),
            "{platform} in the matrix"
        );
    }
    assert!(release.contains("ubuntu-22.04"));
    assert!(release.contains("Cargo.toml") && release.contains("does not match"));
    assert!(release.contains("gh release create"));
    assert!(release.contains("--prerelease"));
    let top = release.split("jobs:").next().unwrap();
    assert!(
        top.contains("contents: read") && !top.contains("contents: write"),
        "write only on the publish job"
    );
    assert!(release.split("publish:").nth(1).unwrap().contains("contents: write"));
    assert!(!release.contains("gridwatch"));

    let mac = root_file("packaging/macos/package.sh");
    assert!(mac.contains("deepdive-v$version-$platform"));
    assert!(mac.contains("$name.tar.gz") && mac.contains("$name.dmg"));
    assert!(mac.contains("deepdive.app/Contents/MacOS") || mac.contains("$app/Contents/MacOS/deepdive"));
    assert!(
        mac.contains("tar -C \"$work\" -czf"),
        "entries start with the folder name, no ./"
    );
    assert!(!mac.contains("gridwatch"));

    let plist = root_file("packaging/macos/Info.plist");
    assert!(plist.contains("io.github.voidnk.deepdive"));
    assert!(plist.contains("public.app-category.photography"));
    assert!(!plist.contains("gridwatch"));

    let iss = root_file("packaging/windows/deepdive.iss");
    assert!(iss.contains("OutputBaseFilename=deepdive-v{#Version}-windows-x86_64-setup"));

    let ci = root_file(".github/workflows/ci.yml");
    assert!(ci.contains("cargo build --release --locked"));
    assert!(ci.contains("packaging/macos/package.sh") && ci.contains("deepdive.iss"));
    assert!(ci.contains("retention-days: 7"));
    assert!(ci.contains("libgtk-3-dev"), "the Linux packages stay");
}

#[test]
fn inno_script_uses_icon_and_lowest_privileges() {
    let iss = root_file("packaging/windows/deepdive.iss");
    assert!(iss.contains("PrivilegesRequired=lowest"));
    assert!(iss.contains("SetupIconFile=..\\icon.ico"));
    assert!(iss.contains("UninstallDisplayIcon={app}\\deepdive.exe"));
    assert!(iss.contains("desktopicon"));
    assert!(!iss.to_lowercase().contains("autostart") && !iss.contains("{userstartup}"));
    assert!(!iss.contains("gridwatch"));
    let guid = iss
        .lines()
        .find_map(|l| l.strip_prefix("AppId={{"))
        .expect("AppId line");
    assert_eq!(guid.len(), 37, "a GUID with the closing brace: {guid}");
    assert!(!guid.contains("6F3B1C6E"), "not gridwatch's GUID");
}

#[test]
fn release_profile_keeps_unwind() {
    let cargo = root_file("Cargo.toml");
    let profile = cargo.split("[profile.release]").nth(1).expect("release profile");
    let profile = profile.split("\n[").next().unwrap();
    for line in [
        "panic = \"unwind\"",
        "lto = \"thin\"",
        "codegen-units = 1",
        "strip = true",
    ] {
        assert!(profile.contains(line), "{line}");
    }
}

#[test]
fn readme_has_install_section() {
    let readme = root_file("README.md");
    let install = readme.split("## Install").nth(1).expect("Install section");
    let install = install.split("\n## ").next().unwrap();
    for word in ["setup.exe", ".dmg", "Open anyway", "tar.gz", "ffprobe", "click"] {
        assert!(install.contains(word), "{word}");
    }
}
