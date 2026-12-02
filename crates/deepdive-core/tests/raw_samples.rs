use std::fs::File;
use std::io::Seek;

use deepdive_core::extract::reader::{BoundedReader, MAX_META_READ};
use deepdive_core::extract::tiff::read_tiff_file;

/// Reads every file in the folder named by `DEEPDIVE_RAW_SAMPLES` (real NEF/CR2/DNG/ARW files).
/// Run with: `DEEPDIVE_RAW_SAMPLES=/path/to/raws cargo test -p deepdive-core --test raw_samples -- --ignored --nocapture`
#[test]
#[ignore]
fn real_raw_samples() {
    let dir = std::env::var("DEEPDIVE_RAW_SAMPLES").expect("set DEEPDIVE_RAW_SAMPLES to a folder with RAW files");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).expect("read sample folder") {
        let path = entry.expect("dir entry").path();
        if !path.is_file() {
            continue;
        }
        let mut f = File::open(&path).expect("open sample");
        let len = f.seek(std::io::SeekFrom::End(0)).expect("seek end");
        let mut r = BoundedReader::new(f, MAX_META_READ);
        let res = read_tiff_file(&mut r, len).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let find = |k: &str| res.tags.iter().find(|t| t.key == k).map(|t| t.val_text.clone());
        let (make, dto) = (find("Make"), find("DateTimeOriginal"));
        println!(
            "{}: make={:?} taken={:?} preview={:?} read={} B",
            path.display(),
            make,
            dto,
            res.preview.as_ref().map(|p| (p.width, p.len)),
            r.bytes_read()
        );
        assert!(make.is_some(), "{}: no Make", path.display());
        assert!(dto.is_some(), "{}: no DateTimeOriginal", path.display());
        assert!(r.bytes_read() < MAX_META_READ, "{}: read too much", path.display());
        checked += 1;
    }
    println!("{checked} sample files checked");
}

/// Every file in `DEEPDIVE_RAW_SAMPLES` yields a thumbnail (embedded/preview/decoded; no ffmpeg needed).
#[test]
#[ignore]
fn real_samples_get_thumbnails() {
    use deepdive_core::extract::ffprobe::Tools;
    use deepdive_core::model::FileKind;
    use deepdive_core::store::PendingThumb;
    use deepdive_core::thumb::{ThumbOutcome, make_thumb};

    let dir = std::env::var("DEEPDIVE_RAW_SAMPLES").expect("set DEEPDIVE_RAW_SAMPLES to a folder with RAW files");
    let tools = Tools {
        ffprobe: None,
        ffmpeg: None,
        timeout: std::time::Duration::from_secs(30),
    };
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).expect("read sample folder") {
        let path = entry.expect("dir entry").path();
        if !path.is_file() {
            continue;
        }
        let name = path.file_name().expect("name").to_string_lossy().into_owned();
        let t = PendingThumb {
            id: 1,
            root_id: 1,
            root_path: dir.clone(),
            rel_path: name.clone(),
            ext: path
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_default(),
            kind: FileKind::Image,
            size: 0,
            mtime: 0,
            orientation: None,
            duration_s: None,
            embedded: None,
        };
        match make_thumb(&t, &tools) {
            Ok(ThumbOutcome::Made(th)) => {
                println!("{name}: {:?} {}x{}", th.source, th.width, th.height);
                assert!(th.width.max(th.height) <= 320);
            }
            other => panic!("{name}: no thumbnail: {other:?}"),
        }
        checked += 1;
    }
    println!("{checked} sample files thumbnailed");
}
