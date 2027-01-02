//! Verification for trusted local builds. Checksums detect corruption, not publisher identity.
//! Only run the self-checks on private copies. Never modify the supplied binaries.
use crate::{INSTALLER, Publisher, Result, runtime, temporary_name};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use zip::ZipArchive;

fn check_worker_version(output: &[u8]) -> Result<()> {
    let expected = format!("veya-worker {}\n", crate::VEYA_VERSION);
    if output != expected.as_bytes() {
        return Err(format!("Expected Veya worker {}", crate::VEYA_VERSION).into());
    }
    Ok(())
}

#[test]
fn worker_version_must_match_the_release() {
    let expected = format!("veya-worker {}\n", crate::VEYA_VERSION);
    check_worker_version(expected.as_bytes()).unwrap();
    assert!(check_worker_version(b"veya-worker 0.1.0\n").is_err());
    assert!(check_worker_version(b"").is_err());
    assert!(check_worker_version(format!("{expected}extra").as_bytes()).is_err());
}

const REQUIRED: &[&str] = &[
    "Glide.exe",
    "Glide.ico",
    "START HERE.txt",
    "vcruntime140.dll",
    "runtime/glide-executor.exe",
    "runtime/veya-worker.exe",
    "runtime/onnxruntime.dll",
    "runtime/msvcp140.dll",
    "runtime/msvcp140_1.dll",
    "runtime/vcruntime140.dll",
    "runtime/vcruntime140_1.dll",
    "runtime/vcomp140.dll",
    "runtime/libgcc_s_seh-1.dll",
    "runtime/libstdc++-6.dll",
    "runtime/libwinpthread-1.dll",
    "runtime/libvosk.dll",
    "runtime/runtimes/win-x64/ggml-base-whisper.dll",
    "runtime/runtimes/win-x64/ggml-cpu-whisper.dll",
    "runtime/runtimes/win-x64/ggml-whisper.dll",
    "runtime/runtimes/win-x64/whisper.dll",
    "runtime/Notices/README.txt",
    "runtime/Notices/Packages.txt",
    "runtime/Notices/Clicky-LICENSE.txt",
    "runtime/Notices/MIT.txt",
    "runtime/Notices/Apache-2.0.txt",
    "runtime/Notices/GPL-3.0.txt",
    "runtime/Notices/Unicode-3.0.txt",
    "runtime/Notices/GCC-exception-3.1.txt",
    "runtime/Notices/OpenBLAS-LAPACK.txt",
    "runtime/Notices/libwinpthread.txt",
    "runtime/Notices/Whisper.net-LICENSE.txt",
    "runtime/Notices/ONNX-LICENSE.txt",
    "runtime/Notices/ONNX-ThirdPartyNotices.txt",
    "runtime/Notices/Rust-crates.txt",
    "runtime/Notices/Rust-library.txt",
];
const MODELS: &[&str] = &[
    "runtime/veya-english-int8.zip",
    "runtime/VEYA-NOTICE.txt",
    "runtime/veya-multilingual-int8.zip",
    "runtime/VEYA-LANGUAGES-NOTICE.txt",
];
const VULKAN_DIR: &str = "runtime/runtimes/vulkan-win-x64";

fn vulkan_files() -> impl Iterator<Item = String> {
    runtime::VULKAN
        .iter()
        .map(|file| format!("{VULKAN_DIR}/{file}"))
}

fn validate(names: &[String]) -> Result<()> {
    let mut files: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    if files.len() != names.len() {
        return Err("Duplicate native release file".into());
    }
    files.remove(INSTALLER);
    for &name in REQUIRED {
        if !files.remove(name) {
            return Err(format!("Missing native release file {name}").into());
        }
    }
    let found = vulkan_files()
        .filter(|name| files.remove(name.as_str()))
        .count();
    if found != 0 && found != runtime::VULKAN.len() {
        return Err("Incomplete Vulkan speech runtime".into());
    }
    let extras = files.len();
    if !matches!(extras, 0 | 2 | 4) || MODELS[..extras].iter().any(|name| !files.contains(name)) {
        return Err(
            "Unexpected file or incomplete Veya packs. Include English before multilingual.".into(),
        );
    }
    Ok(())
}

pub(super) fn check_size(name: &str, size: u64) -> Result<()> {
    let limit = if name.ends_with(".zip") {
        965_000_000
    } else {
        128 << 20
    };
    if size == 0 || size > limit {
        return Err(format!("Invalid size for {name}").into());
    }
    Ok(())
}

pub fn layout(folder: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    if !folder.is_absolute() || !runtime::plain(folder)?.is_dir() {
        return Err("Expected an absolute Glide staging folder".into());
    }
    let mut dirs = vec![folder.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = runtime::plain(&path)?;
            let name = path
                .strip_prefix(folder)?
                .to_str()
                .ok_or("Non-Unicode filename")?
                .replace('\\', "/");
            if meta.is_dir()
                && matches!(
                    name.as_str(),
                    "runtime"
                        | "runtime/Notices"
                        | "runtime/runtimes"
                        | "runtime/runtimes/win-x64"
                        | VULKAN_DIR
                )
            {
                if name == VULKAN_DIR && fs::read_dir(&path)?.next().is_none() {
                    return Err("Empty Vulkan speech runtime".into());
                }
                dirs.push(path);
            } else if meta.is_file() {
                check_size(&name, meta.len())?;
                names.push(name);
            } else {
                return Err(format!("Unexpected staging entry {name}").into());
            }
        }
    }
    validate(&names)?;
    names.sort_unstable();
    Ok(names)
}

fn digest(mut source: impl Read) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut source, &mut hash)?;
    Ok(format!("{:X}", hash.finalize()))
}

// An older signed Setup can have the right publisher and still install a
// different release. Compare the numeric resources before executing any app.
pub(super) fn check_file_version(path: &Path, expected: [u16; 4]) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FFI_SIGNATURE, VS_FIXEDFILEINFO,
        VerQueryValueW,
    };
    use windows_sys::core::w;

    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let invalid = || format!("Invalid version resource in {}", path.display());
    // SAFETY: the NUL-terminated path and version buffer outlive both queries.
    // Read the fixed structure only when the result lies within that buffer.
    let info = unsafe {
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), null_mut());
        if size == 0 || size > 1024 * 1024 {
            return Err(invalid().into());
        }
        let mut buffer = vec![0u8; size as usize];
        let mut block = null_mut();
        let mut len = 0;
        if GetFileVersionInfoW(wide.as_ptr(), 0, size, buffer.as_mut_ptr().cast()) == 0
            || VerQueryValueW(buffer.as_ptr().cast(), w!("\\"), &mut block, &mut len) == 0
            || len as usize != size_of::<VS_FIXEDFILEINFO>()
            || len > size
            || (block as usize).wrapping_sub(buffer.as_ptr() as usize) > (size - len) as usize
        {
            return Err(invalid().into());
        }
        block.cast::<VS_FIXEDFILEINFO>().read_unaligned()
    };
    let version = [
        (info.dwFileVersionMS >> 16) as u16,
        info.dwFileVersionMS as u16,
        (info.dwFileVersionLS >> 16) as u16,
        info.dwFileVersionLS as u16,
    ];
    if info.dwSignature != VS_FFI_SIGNATURE as u32 || version != expected {
        return Err(format!(
            "Unexpected version in {}. Found {version:?}, expected {expected:?}",
            path.display()
        )
        .into());
    }
    Ok(())
}

// Validate the executable type and absence of a CLR data directory. The Inno
// installer has an x86 bootstrap executable even when the payload is x64.
pub(super) fn native(mut source: impl Read + Seek, name: &str) -> Result<()> {
    let mut dos = [0; 64];
    source.read_exact(&mut dos)?;
    let offset = u32::from_le_bytes(dos[60..].try_into()?);
    source.seek(SeekFrom::Start(offset.into()))?;
    let mut header = [0; 24];
    source.read_exact(&mut header)?;
    let machine = u16::from_le_bytes(header[4..6].try_into()?);
    let size = u16::from_le_bytes(header[20..22].try_into()?);
    let flags = u16::from_le_bytes(header[22..24].try_into()?);
    let (magic, directories) = match machine {
        0x8664 => (0x20b_u16, 112),
        0x14c if name == INSTALLER => (0x10b_u16, 96),
        _ => return Err(format!("Unexpected PE machine in {name}").into()),
    };
    let mut optional = vec![0; usize::from(size)];
    source.read_exact(&mut optional)?;
    let clr = directories + 14 * 8;
    if &dos[..2] != b"MZ"
        || &header[..4] != b"PE\0\0"
        || flags & 2 == 0
        || (flags & 0x2000 != 0) != name.ends_with(".dll")
        || optional.len() < clr + 8
        || optional[..2] != magic.to_le_bytes()
        || optional[clr..clr + 8] != [0; 8]
    {
        return Err(format!("Expected a native executable or library for {name}").into());
    }
    Ok(())
}

pub(super) struct Stage {
    dir: PathBuf,
    pins: BTreeMap<String, String>,
}

impl Stage {
    pub(super) fn app(&self) -> PathBuf {
        self.dir.join("Glide")
    }

    fn new() -> Result<Self> {
        let project = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let mut root = project.to_path_buf();
        for part in [".tmp", "glide-pack", "verify"] {
            root.push(part);
            if let Err(err) = fs::create_dir(&root)
                && err.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(err.into());
            }
            if !runtime::plain(&root)?.is_dir() {
                return Err("Expected a temporary directory".into());
            }
        }
        let pins = runtime::pins("Bilingual")?;
        let dir = root.join(temporary_name());
        fs::create_dir(&dir)?;
        Ok(Self { dir, pins })
    }

    // The name must already have passed validate(). Never unpack the nested
    // checkpoints: stream their entire contents through SHA-256 instead.
    fn accept(
        &self,
        name: &str,
        size: u64,
        input: impl Read,
        publisher: Option<&Publisher>,
    ) -> Result<()> {
        check_size(name, size)?;
        let pin = name
            .strip_prefix("runtime/")
            .and_then(|key| self.pins.get(key));
        if name.starts_with("runtime/") && name.ends_with(".dll") && pin.is_none() {
            return Err(format!("Missing DLL pin for {name}").into());
        }
        if name.ends_with(".zip") {
            return runtime::transfer(
                input,
                io::sink(),
                size,
                pin.ok_or("Unpinned Veya pack")?,
                name,
            );
        }
        let path = self.app().join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        let mut output = File::create_new(&path)?;
        if let Some(hash) = pin {
            runtime::transfer(input, &mut output, size, hash, name)?;
        } else if io::copy(&mut input.take(size + 1), &mut output)? != size {
            return Err(format!("Length mismatch for {name}").into());
        }
        drop(output);
        if name.ends_with(".dll") || name.ends_with(".exe") {
            native(File::open(&path)?, name)?;
        }
        // The allowlist admits only first-party EXEs. Check setup whenever
        // present, even if the caller didn't require it to be included.
        if name.ends_with(".exe")
            && let Some(publisher) = publisher
        {
            publisher.verify(&path, &runtime::read_locked(&path)?)?;
        }
        Ok(())
    }

    fn run(&self, argument: &str, expected: i32) -> Result<()> {
        let mut command = Command::new(self.dir.join("Glide/Glide.exe"));
        for (key, _) in env::vars_os() {
            let uppercase = key.to_string_lossy().to_ascii_uppercase();
            if ["CLICKY_", "GLIDE_", "VEYA", "DOTNET_", "COREHOST_"]
                .iter()
                .any(|key| uppercase.starts_with(key))
            {
                command.env_remove(key);
            }
        }
        if argument == "--check-model"
            && let Some(model) = env::var_os("CLICKY_VEYA_MODEL")
        {
            let path = PathBuf::from(model);
            if !path.is_absolute() || !path.is_dir() {
                return Err(
                    "Set CLICKY_VEYA_MODEL to an absolute directory with the English checkpoint"
                        .into(),
                );
            }
            command.env("CLICKY_VEYA_MODEL", path);
        }
        let system =
            PathBuf::from(env::var_os("SystemRoot").ok_or("Missing SystemRoot")?).join("System32");
        let mut child = command
            .arg(argument)
            .env("PATH", system)
            .env("TEMP", &self.dir)
            .env("TMP", &self.dir)
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()?;
        let started = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                if status.code() == Some(expected) {
                    return Ok(());
                }
                return Err(format!("Glide {argument}: {status}, expected {expected}").into());
            }
            if started.elapsed() >= Duration::from_secs(180) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Glide {argument} timed out").into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn check(&self, check_model: bool) -> Result<()> {
        let app = self.app();
        let runtime = app.join("runtime");
        let version = crate::build::check_version()?;
        check_file_version(&app.join("Glide.exe"), version)?;
        let installer = app.join(INSTALLER);
        if installer.try_exists()? {
            check_file_version(&installer, version)?;
        }
        if digest(File::open(app.join("vcruntime140.dll"))?)?
            != digest(File::open(runtime.join("vcruntime140.dll"))?)?
        {
            return Err("Mismatched VC runtime".into());
        }
        let packages = fs::read_to_string(runtime.join("Notices/Packages.txt"))?;
        if app.join(VULKAN_DIR).is_dir()
            != packages.lines().any(|line| line == runtime::VULKAN_PACKAGE)
        {
            return Err("Vulkan libraries and package notice disagree".into());
        }
        let notices = fs::read_to_string(runtime.join("Notices/Rust-crates.txt"))?;
        for item in [
            "veya-core ",
            "laya-onnx ",
            "Oniguruma LICENSE",
            "zip ",
            "flate2 ",
            "zlib-rs ",
            "zeroize ",
        ] {
            if !notices.contains(item) {
                return Err(format!("Missing Rust notice for {item}").into());
            }
        }
        self.run("--check-install", 0)?;
        let worker = Command::new(runtime.join("veya-worker.exe"))
            .arg("--version")
            .current_dir(&runtime)
            .creation_flags(0x0800_0000)
            .output()?;
        if !worker.status.success() {
            return Err("Veya worker version check failed".into());
        }
        check_worker_version(&worker.stdout)?;
        if check_model {
            self.run("--check-model", 0)?;
        }
        for helper in ["glide-executor.exe", "veya-worker.exe"] {
            // A trailing byte leaves a runnable PE but invalidates its embedded pin.
            let path = runtime.join(helper);
            let len = fs::metadata(&path)?.len();
            File::options().append(true).open(&path)?.write_all(&[0])?;
            let rejection = self.run("--check-install", 1);
            File::options().write(true).open(&path)?.set_len(len)?;
            rejection?;
        }
        self.run("--check-install", 0)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // Only files from the immutable allowlist under this invocation's
        // exclusive directory. Unknown entries are left in place.
        let app = self.app();
        for name in REQUIRED
            .iter()
            .copied()
            .chain([INSTALLER])
            .chain(MODELS.iter().copied())
        {
            let _ = fs::remove_file(app.join(name));
        }
        for name in vulkan_files() {
            let _ = fs::remove_file(app.join(name));
        }
        for dir in [
            VULKAN_DIR,
            "runtime/runtimes/win-x64",
            "runtime/runtimes",
            "runtime/Notices",
            "runtime",
        ] {
            let _ = fs::remove_dir(app.join(dir));
        }
        let _ = fs::remove_dir(app);
        let _ = fs::remove_dir(&self.dir);
    }
}

pub(super) fn bundle(
    bundle: &Path,
    with_installer: bool,
    check_model: bool,
    publisher: Option<&Publisher>,
) -> Result<Stage> {
    let names = layout(bundle)?;
    if with_installer && !names.iter().any(|name| name == INSTALLER) {
        return Err("Missing native installer".into());
    }
    let stage = Stage::new()?;
    for name in names {
        let file = runtime::read_locked(&bundle.join(&name))?;
        stage.accept(
            &name,
            file.metadata()?.len(),
            BufReader::new(file),
            publisher,
        )?;
    }
    stage.check(check_model)?;
    Ok(stage)
}

pub fn release(
    archive: &Path,
    with_installer: bool,
    check_model: bool,
    publisher: Option<&Publisher>,
) -> Result<()> {
    let mut file = runtime::read_locked(archive)?;
    let name = archive
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("Expected a release archive")?;
    let mut checksum = String::new();
    runtime::read_locked(&archive.with_file_name(format!("{name}.sha256")))?
        .take(512)
        .read_to_string(&mut checksum)?;
    if checksum.len() == 512 || checksum.trim_end() != format!("{}  {name}", digest(&mut file)?) {
        return Err("Release checksum mismatch".into());
    }
    file.rewind()?;
    let mut zip = ZipArchive::new(BufReader::new(file))?;
    if zip.has_duplicate_names()
        || zip.len() > REQUIRED.len() + runtime::VULKAN.len() + MODELS.len() + 1
        || zip.has_overlapping_entries()?
    {
        return Err("Unexpected, duplicate or overlapping release entries".into());
    }
    let mut names = Vec::new();
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let path = entry.name()?;
        if !entry.is_file() || path.as_bytes() != entry.name_raw() {
            return Err("Expected regular files with unambiguous paths".into());
        }
        let name = path
            .strip_prefix("Glide/")
            .ok_or("Expected a Glide/ release")?;
        check_size(name, entry.size())?;
        names.push(name.to_owned());
    }
    validate(&names)?;
    if with_installer && !names.iter().any(|name| name == INSTALLER) {
        return Err("Missing native installer".into());
    }
    let stage = Stage::new()?;
    for (index, name) in names.iter().enumerate() {
        let entry = zip.by_index(index)?;
        stage.accept(name, entry.size(), entry, publisher)?;
    }
    stage.check(check_model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_accepts_only_complete_model_packs() {
        let mut files: Vec<_> = REQUIRED.iter().map(|s| s.to_string()).collect();
        assert!(validate(&files).is_ok());
        files.push(INSTALLER.into());
        assert!(validate(&files).is_ok());
        for (index, name) in MODELS.iter().enumerate() {
            files.push(name.to_string());
            assert_eq!(validate(&files).is_ok(), index % 2 == 1);
        }
        for unexpected in ["Glide.exe", "glide.exe", "runtime/../Other.exe"] {
            files.push(unexpected.into());
            assert!(validate(&files).is_err());
            files.pop();
        }
        files.drain(REQUIRED.len() + 1..REQUIRED.len() + 3);
        assert!(validate(&files).is_err());
    }

    #[test]
    fn vulkan_must_be_complete_and_never_replaces_cpu() {
        let mut files: Vec<_> = REQUIRED.iter().map(|s| s.to_string()).collect();
        for (index, name) in vulkan_files().enumerate() {
            files.push(name);
            assert_eq!(validate(&files).is_ok(), index + 1 == runtime::VULKAN.len());
        }
        files.extend(MODELS.iter().map(|s| s.to_string()));
        files.push(INSTALLER.into());
        assert!(validate(&files).is_ok());
        files.push(format!("{VULKAN_DIR}/unexpected.dll"));
        assert!(validate(&files).is_err());
        files.pop();
        files.retain(|name| name != "runtime/runtimes/win-x64/whisper.dll");
        assert!(validate(&files).is_err());
    }

    #[test]
    fn stage_checks_vulkan_bytes_against_the_app_manifest() {
        let stage = Stage::new().unwrap();
        for name in vulkan_files() {
            let err = stage.accept(&name, 3, &b"bad"[..], None).unwrap_err();
            assert!(
                err.to_string().contains("SHA-256 mismatch"),
                "{name}: {err}"
            );
        }
    }

    #[test]
    fn model_pins_and_size_caps_cannot_be_bypassed() {
        assert!(check_size("Glide.exe", (128 << 20) + 1).is_err());
        assert!(check_size("Glide.exe", 0).is_err());
        assert!(check_size(MODELS[0], 965_000_001).is_err());
        let pins = runtime::pins("Bilingual").unwrap();
        for name in MODELS {
            let pin = &pins[name.strip_prefix("runtime/").unwrap()];
            assert!(runtime::transfer(&b"bad"[..], io::sink(), 3, pin, name).is_err());
        }
    }

    fn unsigned_pe() -> Vec<u8> {
        let mut header = vec![0; 328];
        header[..2].copy_from_slice(b"MZ");
        header[60] = 64;
        header[64..70].copy_from_slice(b"PE\0\0\x64\x86");
        header[84] = 240;
        header[86] = 2;
        header[88..90].copy_from_slice(&0x20b_u16.to_le_bytes());
        header
    }

    #[test]
    fn signed_verification_checks_every_exe_including_optional_setup() {
        let stage = Stage::new().unwrap();
        let publisher = Publisher::parse(&"ab".repeat(32)).unwrap();
        let image = unsigned_pe();
        for name in REQUIRED
            .iter()
            .copied()
            .chain([INSTALLER])
            .filter(|n| n.ends_with(".exe"))
        {
            let err = stage
                .accept(name, image.len() as u64, &image[..], Some(&publisher))
                .unwrap_err();
            assert!(err.to_string().contains("Authenticode"), "{name}: {err}");
        }
    }

    #[test]
    fn missing_version_resource_cannot_pass() {
        let stage = Stage::new().unwrap();
        let file = stage.dir.join("unversioned.exe");
        fs::write(&file, unsigned_pe()).unwrap();
        let result = check_file_version(&file, crate::build::check_version().unwrap());
        fs::remove_file(file).unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn reject_clr_wrong_machine_and_wrong_kind() {
        let mut header = unsigned_pe();
        let check = |input: &[u8], name| native(io::Cursor::new(input), name);
        assert!(check(&header, "Glide.exe").is_ok());
        assert!(check(&header, "model.dll").is_err());
        header[88 + 112 + 14 * 8] = 1;
        assert!(check(&header, "Glide.exe").is_err());
        header[68..70].copy_from_slice(&0x14c_u16.to_le_bytes());
        header[88..90].copy_from_slice(&0x10b_u16.to_le_bytes());
        assert!(check(&header, "Glide.exe").is_err());
        assert!(check(&header, INSTALLER).is_ok());
    }
}
