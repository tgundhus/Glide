//! Read-only model audit for the Downloads worker. Never install, launch a
//! model, or follow a redirected path to discover whether a pack is current.
use super::{
    Pack, REPLIES, VOSK, assets, checkpoint, location, models, speaker_directory, whisper,
};
use crate::{catalog::fixed_drive, synth::voices, veya, voice};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Missing,
    Ready,
    Repair,
    Unavailable,
    BrokenRuntime,
}

use Status::*;
type Probe<T> = Result<T, Status>;

struct Scan<'a> {
    cancel: &'a AtomicBool,
    buffer: Vec<u8>,
}

fn valid_part(part: &str) -> bool {
    !part.is_empty()
        && !part.ends_with([' ', '.'])
        && !part.contains([':', '/', '\\'])
        && !part.chars().any(char::is_control)
}

// Call only after pinning the parent. Do not hydrate offline cloud files.
fn local(path: &Path, directory: bool) -> Probe<(File, u64)> {
    let meta = fs::symlink_metadata(path).map_err(|err| match err.kind() {
        ErrorKind::NotFound => Missing,
        _ => Unavailable,
    })?;
    let skip = FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_DEVICE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    if meta.file_attributes() & skip != 0 || meta.is_dir() != directory {
        return Err(Unavailable);
    }
    voices::lease(path, directory).map_err(|_| Unavailable)
}

fn component(error: Status) -> Status {
    if error == Missing { Repair } else { error }
}

impl<'scan> Scan<'scan> {
    fn new(cancel: &'scan AtomicBool) -> Self {
        Self {
            cancel,
            buffer: Vec::new(),
        }
    }

    fn poll(&self) -> Probe<()> {
        if self.cancel.load(Ordering::Acquire) {
            Err(Unavailable)
        } else {
            Ok(())
        }
    }

    // Distinguish an absent directory from an unreadable one. Resolving the
    // full path first would already traverse intermediate junctions.
    fn directory(&self, path: &Path) -> Probe<Vec<File>> {
        self.poll()?;
        let raw = path
            .to_str()
            .filter(|p| fixed_drive(p))
            .ok_or(Unavailable)?;
        let mut base = PathBuf::from(&raw[..3]);
        let mut held = Vec::new();
        for part in raw[3..].split('\\') {
            self.poll()?;
            if !valid_part(part) {
                return Err(Unavailable);
            }
            base.push(part);
            held.push(local(&base, true)?.0);
        }
        Ok(held)
    }

    fn digest(&mut self, mut file: impl Read, size: u64) -> Probe<String> {
        if self.buffer.is_empty() {
            self.buffer.resize(128 * 1024, 0);
        }
        let mut hash = Sha256::new();
        let mut remaining = size;
        while remaining != 0 {
            self.poll()?;
            let take = remaining.min(self.buffer.len() as u64) as usize;
            let count = file
                .read(&mut self.buffer[..take])
                .map_err(|_| Unavailable)?;
            if count == 0 {
                return Err(Repair);
            }
            hash.update(&self.buffer[..count]);
            remaining -= count as u64;
        }
        self.poll()?;
        Ok(format!("{:X}", hash.finalize()))
    }

    fn manifest<'a>(
        &mut self,
        base: &Path,
        files: impl Iterator<Item = (&'a str, Option<u64>, &'a str)>,
    ) -> Probe<()> {
        let _held = self.directory(base)?;
        // Stat all components before hashing a large tensor sidecar.
        let mut checks = Vec::new();
        for (name, size, expected) in files {
            self.poll()?;
            let path = base.join(name.replace('/', "\\"));
            let parent = path.parent().ok_or(Unavailable)?;
            let _parents = if parent != base {
                self.directory(parent).map_err(component)?
            } else {
                Vec::new()
            };
            let (file, length) = local(&path, false).map_err(component)?;
            if length == 0 || size.map_or(length > 80_000_000, |n| n != length) {
                return Err(Repair);
            }
            checks.push((file, length, expected));
        }
        for (file, length, expected) in checks {
            if self.digest(file, length)? != expected {
                return Err(Repair);
            }
        }
        Ok(())
    }

    fn whisper_file(&mut self, path: &Path, size: u64, expected: &str) -> Probe<()> {
        let _parents = self.directory(path.parent().ok_or(Unavailable)?)?;
        let (file, length) = local(path, false)?;
        if size != length || self.digest(file, length)? != expected {
            return Err(Repair);
        }
        Ok(())
    }

    fn whisper(&mut self, pack: Pack, dir: &Path) -> Probe<()> {
        let (name, size, expected) = whisper(pack);
        let bundled = dir.join("models").join(name);
        let bundled_result = self.whisper_file(&bundled, size, expected);
        if !matches!(bundled_result, Err(Missing | Repair)) {
            return bundled_result;
        }
        // The recognizer also falls back to a verified per-user replacement.
        let installed = models().map_err(|_| Unavailable)?.join(name);
        if installed == bundled {
            return bundled_result.map_err(|status| {
                if status == Missing {
                    Missing
                } else {
                    Unavailable
                }
            });
        }
        match self.whisper_file(&installed, size, expected) {
            Err(Missing) => bundled_result,
            result => result,
        }
    }

    fn tree(&mut self, base: &Path, limit: usize, bytes: u64, expected: &str) -> Probe<()> {
        let _held = self.directory(base)?;
        let mut tree = Tree {
            entries: Vec::with_capacity(limit),
            limit,
            remaining: bytes,
        };
        tree.visit(self, base, "", 0).map_err(component)?;
        if tree.remaining != 0 || tree.entries.len() != limit || tree.digest() != expected {
            return Err(Repair);
        }
        Ok(())
    }

    fn folder(&mut self, pack: Pack, dir: &Path) -> Probe<()> {
        let (relative, variable) = match pack {
            Pack::English => (checkpoint(pack).0, Some("CLICKY_VEYA_MODEL")),
            Pack::Multilingual => (checkpoint(pack).0, Some("CLICKY_VEYA_MULTILINGUAL")),
            Pack::ReplyVoices => (REPLIES, None),
            _ => unreachable!(),
        };
        let mut inspect = |path: &Path| {
            if pack == Pack::ReplyVoices {
                self.tree(path, 401, 144_867_245, voices::TREE)
            } else {
                self.manifest(
                    path,
                    checkpoint(pack)
                        .2
                        .iter()
                        .map(|&(name, n, hash)| (name, Some(n), hash)),
                )
            }
        };
        // Same precedence as location(), without an is_dir() on an unchecked
        // bundled path. Neither bundled nor override files can be repaired here.
        if let Some(path) = variable
            .and_then(std::env::var_os)
            .filter(|s| !s.to_string_lossy().trim().is_empty())
        {
            return inspect(Path::new(&path)).map_err(|_| Unavailable);
        }
        match inspect(&dir.join("models").join(relative)) {
            Ok(()) => Ok(()),
            Err(Missing) => inspect(&models().map_err(|_| Unavailable)?.join(relative)),
            Err(_) => Err(Unavailable),
        }
    }

    fn inspect(&mut self, pack: Pack, dir: &Path) -> Probe<()> {
        self.poll()?;
        match pack {
            Pack::English | Pack::Multilingual | Pack::ReplyVoices => self.folder(pack, dir),
            Pack::WhisperSmall | Pack::WhisperTurbo => self.whisper(pack, dir),
            Pack::Vosk => {
                let loc = location(pack, dir, VOSK).map_err(|_| Unavailable)?;
                self.manifest(
                    &loc.path,
                    voice::VOSK_FILES
                        .iter()
                        .map(|&(name, hash)| (name, None, hash)),
                )
                .map_err(|status| {
                    if loc.read_only.is_some() {
                        Unavailable
                    } else {
                        status
                    }
                })
            }
            Pack::Meeting => {
                let base = speaker_directory().map_err(|_| Unavailable)?;
                self.tree(&base, 36, 173_967_299, assets::SPEAKER_TREE)
            }
        }
    }
}

// Match voices::verify_tree exactly, with cancellation inside every file and
// no need to keep the full runtime locked while inspecting the remaining files.
struct Tree {
    entries: Vec<(String, String)>,
    limit: usize,
    remaining: u64,
}

impl Tree {
    fn visit(&mut self, scan: &mut Scan<'_>, path: &Path, prefix: &str, depth: usize) -> Probe<()> {
        if depth > 3 {
            return Err(Repair);
        }
        for item in fs::read_dir(path).map_err(|_| Unavailable)? {
            scan.poll()?;
            let item = item.map_err(|_| Unavailable)?;
            let name = item.file_name().into_string().map_err(|_| Unavailable)?;
            if !valid_part(&name) || self.entries.len() >= self.limit {
                return Err(Repair);
            }
            let dir = item.file_type().map_err(|_| Unavailable)?.is_dir();
            let path = item.path();
            let (handle, len) = local(&path, dir)?;
            let name = format!("{prefix}{name}");
            if dir {
                let child = format!("{name}/");
                self.entries.push((name, "/".to_owned()));
                self.visit(scan, &path, &child, depth + 1)?;
            } else {
                if len == 0 {
                    return Err(Repair);
                }
                self.remaining = self.remaining.checked_sub(len).ok_or(Repair)?;
                self.entries.push((name, scan.digest(handle, len)?));
            }
        }
        Ok(())
    }

    fn digest(mut self) -> String {
        self.entries
            .sort_unstable_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        let mut hash = Sha256::new();
        for (path, content) in self.entries {
            hash.update(path.as_bytes());
            hash.update([0]);
            hash.update(content);
            hash.update(b"\n");
        }
        format!("{:X}", hash.finalize())
    }
}

/// Probe a local archive without following a redirected ancestor.
pub(super) fn local_file_size(path: &Path) -> Option<u64> {
    if !valid_part(path.file_name()?.to_str()?) {
        return None;
    }
    let _parents = Scan::new(&AtomicBool::new(false))
        .directory(path.parent()?)
        .ok()?;
    Some(local(path, false).ok()?.1)
}

// All seven packs share just three required runtimes. Check each once per
// background scan, before hashing the much larger models that depend on it.
#[derive(Default)]
struct Runtimes {
    onnx: OnceLock<bool>,
    whisper: OnceLock<bool>,
    vosk: OnceLock<bool>,
}

impl Runtimes {
    fn ready(&self, pack: Pack, dir: &Path, scan: &mut Scan<'_>) -> bool {
        let (slot, base, files) = match pack {
            Pack::English | Pack::Multilingual | Pack::ReplyVoices => {
                return *self.onnx.get_or_init(|| {
                    scan.manifest(
                        dir,
                        std::iter::once(("onnxruntime.dll", Some(16_462_648), veya::RUNTIME)),
                    )
                    .is_ok()
                });
            }
            Pack::WhisperSmall | Pack::WhisperTurbo | Pack::Meeting => (
                &self.whisper,
                dir.join(r"runtimes\win-x64"),
                voice::WHISPER_DLLS,
            ),
            Pack::Vosk => (&self.vosk, dir.to_owned(), voice::VOSK_DLLS),
        };
        *slot.get_or_init(|| {
            scan.manifest(&base, files.iter().map(|&(name, hash)| (name, None, hash)))
                .is_ok()
        })
    }
}

pub(super) fn runtime_ready(pack: Pack, dir: &Path, cancel: &AtomicBool) -> bool {
    Runtimes::default().ready(pack, dir, &mut Scan::new(cancel))
}

/// Run from the Downloads worker. Reports may arrive concurrently. Only a
/// complete pass is suitable for computing an installation plan.
pub fn scan(
    dir: &Path,
    cancel: &AtomicBool,
    report: impl Fn(Pack, Status) + Sync,
) -> Option<Vec<(Pack, Status)>> {
    let runtimes = Runtimes::default();
    scan_with(
        cancel,
        |pack| {
            let mut scan = Scan::new(cancel);
            let status = if runtimes.ready(pack, dir, &mut scan) {
                scan.inspect(pack, dir).err().unwrap_or(Ready)
            } else {
                BrokenRuntime
            };
            (!cancel.load(Ordering::Acquire)).then_some(status)
        },
        report,
    )
}

fn scan_with(
    cancel: &AtomicBool,
    inspect: impl Fn(Pack) -> Option<Status> + Sync,
    report: impl Fn(Pack, Status) + Sync,
) -> Option<Vec<(Pack, Status)>> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    // Start the longest reads first. A missing model costs only a directory
    // probe, so let each worker claim its next component as soon as it finishes.
    let mut pending = super::packs().to_vec();
    pending.sort_by_key(|pack| match pack {
        Pack::Multilingual | Pack::WhisperTurbo => 0,
        Pack::English => 1,
        Pack::WhisperSmall => 2,
        _ => 3,
    });
    let next = AtomicUsize::new(0);
    let run = || {
        let mut completed = Vec::new();
        while !cancel.load(Ordering::Acquire) {
            let Some(&pack) = pending.get(next.fetch_add(1, Ordering::Relaxed)) else {
                break;
            };
            let status = inspect(pack)?;
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            report(pack, status);
            completed.push((pack, status));
        }
        Some(completed)
    };
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(4);
    thread::scope(|scope| {
        let mut helpers = Vec::new();
        for _ in 1..workers {
            if cancel.load(Ordering::Acquire) || next.load(Ordering::Relaxed) >= pending.len() {
                break;
            }
            let Ok(handle) = thread::Builder::new().spawn_scoped(scope, run) else {
                break;
            };
            helpers.push(handle);
        }
        // The caller also drains the queue if no helpers could be started.
        let mut results = run()?;
        for helper in helpers {
            results.extend(helper.join().ok()??);
        }
        (!cancel.load(Ordering::Acquire) && results.len() == pending.len()).then_some(results)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_cancelled_scan_returns_no_status_for_any_pack() {
        let cancel = AtomicBool::new(true);
        assert_eq!(scan(Path::new("unused"), &cancel, |_, _| panic!()), None);
    }

    #[test]
    fn parallel_scan_reports_and_returns_every_component_once() {
        let cancel = AtomicBool::new(false);
        let reported = std::sync::Mutex::new(Vec::new());
        let expected = |p| if p == Pack::English { Ready } else { Missing };
        let results = scan_with(
            &cancel,
            |p| Some(expected(p)),
            |p, s| reported.lock().unwrap().push((p, s)),
        )
        .unwrap();
        for list in [results, reported.into_inner().unwrap()] {
            assert_eq!(list.len(), super::super::packs().len());
            for &pack in super::super::packs() {
                assert!(list.contains(&(pack, expected(pack))));
            }
        }
    }

    #[test]
    fn cancellation_after_progress_discards_the_partial_plan() {
        let cancel = AtomicBool::new(false);
        let result = scan_with(
            &cancel,
            |_| Some(Ready),
            |_, _| cancel.store(true, Ordering::Release),
        );
        assert!(cancel.load(Ordering::Acquire));
        assert!(result.is_none());
    }

    #[test]
    fn cancellation_stops_before_the_next_chunk() {
        struct CancelAfterRead<'a>(&'a AtomicBool);
        impl Read for CancelAfterRead<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(!self.0.swap(true, Ordering::AcqRel));
                Ok(buf.len())
            }
        }
        let cancel = AtomicBool::new(false);
        assert_eq!(
            Scan::new(&cancel).digest(CancelAfterRead(&cancel), 512 * 1024),
            Err(Unavailable)
        );
    }

    #[test]
    fn existing_bytes_are_verified_even_when_the_size_matches() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let data = include_bytes!("../../Cargo.toml");
        let digest = format!("{:X}", Sha256::digest(data));
        let size = Some(data.len() as u64);
        let cancel = AtomicBool::new(false);
        let mut audit = Scan::new(&cancel);
        let mut verify =
            |file: &str, hash: &str| audit.manifest(root, std::iter::once((file, size, hash)));
        assert_eq!(verify("Cargo.toml", &digest), Ok(()));
        assert_eq!(verify("Cargo.toml", &"0".repeat(64)), Err(Repair));
        assert_eq!(verify("missing-pack-component.bin", &digest), Err(Repair));
        assert_eq!(
            audit
                .directory(&root.join("missing-pack-directory"))
                .unwrap_err(),
            Missing
        );
    }

    #[test]
    fn metadata_probe_requires_a_local_file() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let data = include_bytes!("../../Cargo.toml");
        assert_eq!(
            local_file_size(&root.join("Cargo.toml")),
            Some(data.len() as u64)
        );
        assert_eq!(local_file_size(&root.join("src")), None);
        assert_eq!(local_file_size(&root.join("missing-runtime.dll")), None);
        assert_eq!(local_file_size(&root.join("Cargo.toml:stream")), None);
    }

    #[test]
    fn refused_paths_do_not_trigger_a_network_lookup() {
        let cancel = AtomicBool::new(false);
        let audit = Scan::new(&cancel);
        for path in [r"\\server\share", r"relative\model", r"C:\models\..\other"] {
            assert_eq!(audit.directory(Path::new(path)).unwrap_err(), Unavailable);
            assert_eq!(local_file_size(&Path::new(path).join("runtime.dll")), None);
        }
    }

    #[test]
    fn tree_encoding_agrees_with_the_voice_loader() {
        let tree = Tree {
            entries: vec![
                ("voice.onnx".into(), format!("{:X}", Sha256::digest(b"abc"))),
                (
                    "data/phondata".into(),
                    format!("{:X}", Sha256::digest(b"sound")),
                ),
                ("data".into(), "/".into()),
            ],
            limit: 3,
            remaining: 0,
        };
        assert_eq!(
            tree.digest(),
            "237B49155A42B42E8E79DBF22912E8B3B1D01BDA2440F8E62F3F12390F33EAEE"
        );
    }
}
