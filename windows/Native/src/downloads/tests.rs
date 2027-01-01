use super::*;
use std::path::PathBuf;
use zip::{ZipWriter, write::SimpleFileOptions};

const ABC: &str = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
const FILES: &[Pin] = &[("tokenizer/sample.json", 3, ABC)];

#[test]
fn corrupt_runtime_files_cannot_offer_a_download_or_claim_readiness() {
    let root = fixture();
    let library = root.join(r"runtimes\win-x64");
    fs::create_dir_all(&library).unwrap();
    for (base, files) in [(&root, voice::VOSK_DLLS), (&library, voice::WHISPER_DLLS)] {
        for (name, _) in files {
            fs::write(base.join(name), b"truncated").unwrap();
        }
    }
    let cancel = AtomicBool::new(false);
    // First remove the ONNX runtime from consideration, then offer a file
    // with the correct length but the wrong contents.
    for populated in [false, true] {
        if populated {
            File::create(root.join("onnxruntime.dll"))
                .unwrap()
                .set_len(16_462_648)
                .unwrap();
        }
        let results = audit::scan(&root, &cancel, |_, status| {
            assert_eq!(status, audit::Status::BrokenRuntime);
        })
        .unwrap();
        assert_eq!(results.len(), packs().len());
        for &pack in packs() {
            assert!(results.contains(&(pack, audit::Status::BrokenRuntime)));
        }
    }
    assert_eq!(
        install(Pack::English, &root, &cancel, |_, _| panic!()).unwrap_err(),
        RUNTIME_REPAIR
    );
    cancel.store(true, Ordering::Release);
    assert_eq!(
        install(Pack::Meeting, &root, &cancel, |_, _| panic!()).unwrap_err(),
        CANCELLED
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn bilingual_install_never_replaces_a_damaged_existing_model_without_repair() {
    let cancel = AtomicBool::new(false);
    let dir = fixture();
    let path = dir.join(r"models\veya\english");
    std::fs::create_dir_all(&path).unwrap();
    let model = path.join("model.onnx");
    std::fs::write(&model, b"untouched").unwrap();
    let location = Location {
        path,
        read_only: None,
    };
    let error = job(&cancel, &mut |_, _| {})
        .install_checkpoint(Pack::English, &dir, location, false)
        .unwrap_err();
    assert!(error.contains("repair"));
    assert_eq!(std::fs::read(model).unwrap(), b"untouched");
    std::fs::remove_dir_all(dir).unwrap();
}

pub(super) fn fixture() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join(r".tmp\native-tests");
    // SAFETY: No pointers or inputs. Each synthetic install has its own directory.
    let id = unsafe { windows::Win32::System::Com::CoCreateGuid() }.unwrap();
    dir.join("downloads").join(format!("{id:?}"))
}

fn archive_file(stage: &stage::Stage, entries: &[(&str, &[u8])]) -> File {
    let mut zip = ZipWriter::new(stage::create(&stage.archive()).unwrap());
    for &(name, data) in entries {
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(data).unwrap();
    }
    let mut file = zip.finish().unwrap();
    file.rewind().unwrap();
    file
}

fn job<'a>(cancel: &'a AtomicBool, progress: &'a mut dyn FnMut(String, Option<u8>)) -> Job<'a> {
    Job {
        cancel,
        progress,
        deadline: Instant::now() + Duration::from_secs(15),
    }
}

#[test]
fn installs_only_the_pinned_offline_checkpoint() {
    let root = fixture();
    let path = root.join("example");
    let stage = stage::Stage::new(&path, 3).unwrap();
    let archive = archive_file(&stage, &[("tokenizer/sample.json", b"abc")]);
    let cancel = AtomicBool::new(false);
    archive::checkpoint(&mut job(&cancel, &mut |_, _| {}), archive, &stage, FILES).unwrap();
    assert!(!path.exists());
    stage.publish(false).unwrap();
    assert_eq!(
        fs::read(path.join("tokenizer/sample.json")).unwrap(),
        b"abc"
    );
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_changed_unpinned_and_oversized_files_before_publication() {
    let root = fixture();
    let path = root.join("example");
    let cancel = AtomicBool::new(false);
    for files in [
        &[("tokenizer/sample.json", b"xyz".as_slice())][..],
        &[("tokenizer/sample.json", b"abc"), ("other", b"123")],
        &[("tokenizer/sample.json", b"abcd")],
        &[("../outside", b"abc")],
    ] {
        let stage = stage::Stage::new(&path, 3).unwrap();
        let archive = archive_file(&stage, files);
        assert!(
            archive::checkpoint(&mut job(&cancel, &mut |_, _| {}), archive, &stage, FILES).is_err()
        );
        assert!(!path.exists());
    }
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    fs::remove_dir(root).unwrap();
}

#[test]
fn cancellation_discards_staging_and_preserves_existing_model() {
    let root = fixture();
    let path = root.join("example");
    let stage = stage::Stage::new(&path, 3).unwrap();
    fs::write(&path, b"previous").unwrap();
    let archive = archive_file(&stage, &[("tokenizer/sample.json", b"abc")]);
    let cancel = AtomicBool::new(false);
    let mut progress = |_: String, _| cancel.store(true, Ordering::Release);
    assert_eq!(
        archive::checkpoint(&mut job(&cancel, &mut progress), archive, &stage, FILES).unwrap_err(),
        CANCELLED
    );
    drop(stage);
    assert_eq!(fs::read(&path).unwrap(), b"previous");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_publication_rolls_back_before_returning() {
    let root = fixture();
    let dir = root.join("model");
    let stage = stage::Stage::new(&dir, 3).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("existing"), b"before").unwrap();
    // No staged payload, so the second rename must fail.
    assert!(stage.publish(true).is_err());
    assert_eq!(fs::read(dir.join("existing")).unwrap(), b"before");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn verified_file_replacement_is_atomic_and_handles_are_released() {
    let root = fixture();
    let file = root.join("model.bin");
    let stage = stage::Stage::new(&file, 3).unwrap();
    fs::write(&file, b"before").unwrap();
    let cancel = AtomicBool::new(false);
    let mut quiet = |_: String, _| {};
    let mut job = job(&cancel, &mut quiet);
    job.copy(
        &b"abc"[..],
        stage::create(&stage.payload()).unwrap(),
        3,
        Some(ABC),
        None,
        INVALID,
    )
    .unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"before");
    stage.publish_file().unwrap();
    job.verify_file(&file, Some(3), ABC).unwrap();
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn staging_refuses_archive_paths_that_leave_the_pack() {
    let root = fixture();
    let stage = stage::Stage::new(&root.join("example"), 3).unwrap();
    let mut folder = stage.folder().unwrap();
    for name in [
        "..",
        "../other",
        r"dir\..\outside",
        "C:/other",
        "file:stream",
        "/other",
        "file.",
    ] {
        assert!(folder.file(name).is_err());
    }
    drop(folder);
    drop(stage);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    fs::remove_dir(root).unwrap();
}

#[test]
fn manifests_are_bounded_and_release_pins_match_the_engines() {
    assert_eq!(packs().len(), 7);
    for asset in REPLY.iter().chain(SPEAKER).chain([
        &assets::VOSK,
        &assets::whisper(Pack::WhisperSmall),
        &assets::whisper(Pack::WhisperTurbo),
    ]) {
        assert!(asset.url.starts_with("https://"));
        assert_eq!(asset.sha256.len(), 64);
        assert!(asset.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(asset.size > 0);
    }
    for pack in [Pack::English, Pack::Multilingual] {
        let (_, _, pins, max) = checkpoint(pack);
        assert_eq!(pins.len(), 4);
        assert!(pins.iter().map(|pin| pin.1).sum::<u64>() < max);
    }
    assert_eq!(
        assets::NOTICE.lines().next(),
        Some("Glide local reply voices")
    );
    assert!(!assets::NOTICE.ends_with('\n') && !assets::ATTRIBUTION.ends_with('\n'));
}

/// Optional real-archive smoke check. Both output folders are unique to this
/// test. Never install into, replace or delete any of the user's own models.
#[test]
fn fresh_guided_setup_matches_and_extracts_both_supplied_checkpoints() {
    let Some(dir) = std::env::var_os("GLIDE_TEST_SETUP_BUNDLE_DIR") else {
        return;
    };
    let dir = Path::new(&dir);
    let missing = packs()
        .iter()
        .map(|&p| (p, audit::Status::Missing))
        .collect::<Vec<_>>();
    let plan = recommend::plan(dir, "turbo-no", &missing);
    assert_eq!(plan.unavailable, None);
    assert_eq!(
        plan.packs,
        [Pack::Multilingual, Pack::WhisperTurbo, Pack::ReplyVoices]
    );
    assert_eq!(
        plan.network_bytes,
        voice::TURBO.1 + REPLY.iter().map(|asset| asset.size).sum::<u64>()
    );
    let root = fixture();
    let mut extracted = 0;
    for pack in [Pack::English, Pack::Multilingual] {
        let (relative, _, files, _) = checkpoint(pack);
        let path = root.join(relative);
        let mut progress = Vec::new();
        let stop = AtomicBool::new(false);
        let mut report = |_: String, pct: Option<u8>| progress.extend(pct);
        Job {
            cancel: &stop,
            progress: &mut report,
            deadline: Instant::now() + Duration::from_secs(120),
        }
        .install_checkpoint(
            pack,
            dir,
            Location {
                path: path.clone(),
                read_only: None,
            },
            true,
        )
        .unwrap();
        assert!(progress.is_sorted());
        assert_eq!(progress.last(), Some(&100));
        for &(name, _, _) in files {
            extracted += fs::metadata(path.join(name)).unwrap().len();
        }
    }
    assert_eq!(plan.local_bytes, extracted);
    eprintln!("Guided setup verified {extracted} bytes from the two offline archives.");
    fs::remove_dir_all(root).unwrap();
}
