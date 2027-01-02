//! Assemble an unmanaged runtime from checked local dependencies. Never trust
//! paths, digests or Cargo notices supplied by a release archive.
use crate::Result;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::process::Command;
use zip::ZipArchive;

type Pins = BTreeMap<String, String>;
const VOICE: &str = include_str!("../../Native/src/voice.rs");
const VEYA: &str = include_str!("../../Native/src/veya.rs");
pub(super) const VULKAN: &[&str] = &[
    "ggml-base-whisper.dll",
    "ggml-cpu-whisper.dll",
    "ggml-vulkan-whisper.dll",
    "ggml-whisper.dll",
    "whisper.dll",
];
pub(super) const VULKAN_PACKAGE: &str = "Whisper.net.Runtime.Vulkan 1.9.1";
const VULKAN_DIR: &str = "runtimes/vulkan-win-x64/";

#[rustfmt::skip]
const BASE: &[(&str, &str)] = &[
    ("msvcp140.dll", "0F885B509A685D2BBFA652FED26B5FB31D88FBDAB0A978C641D1C7B8AA460AA9"),
    ("msvcp140_1.dll", "BFAD5AEF4C63A669E3C140655CDFDF395B6C979B400A447BD5DCB65ED8826C3D"),
    ("vcruntime140.dll", "D5E4D9A3E835FA679450145D6A7D94E36573A509317111904D9B3712C30D9066"),
    ("vcruntime140_1.dll", "1F2D41C4AA5DB0BC33EBF7B66D72943A817D7CE6CBE880502A9403823633093F"),
    ("vcomp140.dll", "55ABA23CDCD6484FBB06F4155B8CA75ADFCE7A881F10AFD0C49457165E677164"),
    ("Notices/ONNX-LICENSE.txt", "C250D6278F0B47A6439FB7592B08B58A55EB9F535AA49A1DB63211C3F982B674"),
    ("Notices/ONNX-ThirdPartyNotices.txt", "C53A76501EF60DB6F865F20599F220761201AC4057683ACEFDAB37D861B86622"),
    ("Notices/Whisper.net-LICENSE.txt", "D9CA846BBB028D80A87027B886DC7DB63BA22DFC6A5E17C4AACE03F62AB644EC"),
    ("Notices/MIT.txt", "636385AAD71B212CCEE76B2FAC6E2103166CF416E435DFF6B18498DF09889643"),
    ("Notices/OpenBLAS-LAPACK.txt", "971D441B69ED5274EFEDF0E6A872C4775895E919CD08CEAA3571EF45644014CC"),
    ("Notices/libwinpthread.txt", "1C8D23063C3772B9435831410B31B51FEF3D9CF2138A442DC367EF5D72239F67"),
];
#[rustfmt::skip]
const ENGLISH: &[(&str, &str)] = &[
    ("veya-english-int8.zip", "155CA7C8746DB39C9F5563223A5CB0DA013855587923BC9BB79AD2D9F761D3AC"),
    ("VEYA-NOTICE.txt", "6B908BB47EAB78259252E16C41F5B675CC790B6A6E1269D4B89E77D2720924C1"),
];
#[rustfmt::skip]
const MULTILINGUAL: &[(&str, &str)] = &[
    ("veya-multilingual-int8.zip", "427769572D6D12C3C18391E9EFB85593093677577EF15D47830BD4CFDC0F4904"),
    ("VEYA-LANGUAGES-NOTICE.txt", "B170208268B0B0AF394D8FBE6DD6713D353F626B380EC772378FC5FE90685A11"),
];

fn table<'a>(source: &'a str, key: &str) -> Result<&'a str> {
    let expr = Regex::new(&format!(r"(?s)\bconst\s+{key}\s*:[^=]+=\s*&\[(.*?)\];"))?;
    Ok(expr
        .captures(source)
        .and_then(|c| c.get(1))
        .ok_or_else(|| format!("Missing native {key} manifest"))?
        .as_str())
}

pub(super) fn pins(models: &str) -> Result<Pins> {
    let mut pins = Pins::new();
    let packs: &[&[(&str, &str)]] = match models {
        "None" => &[BASE],
        "English" => &[BASE, ENGLISH],
        "Bilingual" => &[BASE, ENGLISH, MULTILINGUAL],
        _ => return Err("Select None, English or Bilingual".into()),
    };
    for &(name, pin) in packs.iter().flat_map(|p| p.iter()) {
        pins.insert(name.into(), pin.into());
    }

    // Extract pins directly from the same sources the app will compile.
    let dll = Regex::new(r#""([^"]+\.dll)"\s*,\s*"([A-F0-9]{64})""#)?;
    for (key, prefix, files) in [
        ("VULKAN_DLLS", VULKAN_DIR, VULKAN),
        (
            "VOSK_DLLS",
            "",
            &[
                "libgcc_s_seh-1.dll",
                "libstdc++-6.dll",
                "libwinpthread-1.dll",
                "libvosk.dll",
            ],
        ),
        (
            "WHISPER_DLLS",
            "runtimes/win-x64/",
            &[
                "ggml-base-whisper.dll",
                "ggml-cpu-whisper.dll",
                "ggml-whisper.dll",
                "whisper.dll",
            ],
        ),
    ] {
        let found: Vec<_> = dll.captures_iter(table(VOICE, key)?).collect();
        if found.len() != files.len() {
            return Err(format!("Review the changed {key} manifest").into());
        }
        for &name in files {
            let hash = found
                .iter()
                .find(|p| &p[1] == name)
                .ok_or_else(|| format!("Missing pin for {name}"))?;
            pins.insert(format!("{prefix}{name}"), hash[2].into());
        }
    }
    let onnx = Regex::new(r#"\bconst\s+RUNTIME\s*:\s*&str\s*=\s*"([A-F0-9]{64})""#)?
        .captures(VEYA)
        .ok_or("Missing ONNX Runtime pin")?;
    pins.insert("onnxruntime.dll".into(), onnx[1].into());
    Ok(pins)
}

// Missing Vulkan support is a valid CPU-only release. Once a Vulkan directory
// is present, every file in the manifest is required and checked by copy().
fn selected_pins(models: &str, vulkan: bool) -> Result<Pins> {
    let mut selected = pins(models)?;
    if !vulkan {
        selected.retain(|name, _| !name.starts_with(VULKAN_DIR));
    }
    Ok(selected)
}

pub(super) fn plain(path: &Path) -> Result<fs::Metadata> {
    let m = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let linked = m.is_symlink();
    if linked || !(m.is_dir() || m.is_file()) {
        return Err(format!("Not a plain file or folder: {}", path.display()).into());
    }
    Ok(m)
}

fn check_cache(root: &Path, folder: &Path, allowed: &Pins) -> Result<()> {
    for item in fs::read_dir(folder)? {
        let path = item?.path();
        let name = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("Invalid dependency name")?
            .replace('\\', "/");
        if plain(&path)?.is_dir() {
            if !allowed
                .keys()
                .any(|key| key.starts_with(&format!("{name}/")))
            {
                return Err(format!("Unexpected dependency folder {name}").into());
            }
            check_cache(root, &path, allowed)?;
        } else if !allowed.contains_key(&name) {
            return Err(format!("Unexpected dependency {name}").into());
        }
    }
    Ok(())
}

pub(super) fn read_locked(path: &Path) -> Result<File> {
    if !plain(path)?.is_file() {
        return Err("Expected a regular file".into());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(1);
    }
    Ok(opts.open(path)?)
}

// The digest covers exactly the bytes written to the new file. Reading one
// byte past the declared length also catches truncated or oversized ZIP entries.
pub(super) fn transfer(
    mut src: impl Read,
    mut dst: impl Write,
    len: u64,
    pin: &str,
    name: &str,
) -> Result<()> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut remaining = len;
    loop {
        let n = src.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        remaining = remaining
            .checked_sub(n as u64)
            .ok_or_else(|| format!("Too much data in {name}"))?;
        hash.update(&buffer[..n]);
        dst.write_all(&buffer[..n])?;
    }
    if remaining != 0 || format!("{:X}", hash.finalize()) != pin {
        return Err(format!("Missing bytes or SHA-256 mismatch in {name}").into());
    }
    Ok(())
}

fn checkpoint(file: &mut File, key: &str) -> Result<()> {
    file.rewind()?;
    let mut zip = ZipArchive::new(file)?;
    let pattern = Regex::new(r#""([^"]+)"\s*,\s*([0-9_]+)\s*,\s*"([A-F0-9]{64})""#)?;
    let mut parts = BTreeMap::new();
    for entry in pattern.captures_iter(table(VEYA, key)?) {
        let len = entry[2].replace('_', "").parse::<u64>()?;
        parts.insert(entry[1].to_owned(), (len, entry[3].to_owned()));
    }
    if parts.len() != 4 || zip.has_duplicate_names() || zip.len() != parts.len() {
        return Err(format!("Review the changed {key} checkpoint").into());
    }
    for (name, (len, pin)) in parts {
        let entry = zip.by_name(&name)?;
        if entry.size() != len {
            return Err(format!("Wrong size in {key}/{name}").into());
        }
        transfer(entry, std::io::sink(), len, &pin, &name)?;
    }
    Ok(())
}

fn copy(root: &Path, name: &str, src: impl Read, len: u64, pin: &str) -> Result<()> {
    let max = if name.ends_with(".zip") {
        965_000_000
    } else {
        64 * 1024 * 1024
    };
    if !(1..=max).contains(&len) {
        return Err(format!("Unexpected size for {name}").into());
    }
    let path = root.join(name);
    fs::create_dir_all(path.parent().ok_or("Invalid dependency path")?)?;
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true).read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0);
    }
    let mut file = opts.open(&path)?;
    transfer(src, &mut file, len, pin, name)?;
    match name {
        "veya-english-int8.zip" => checkpoint(&mut file, "ENGLISH")?,
        "veya-multilingual-int8.zip" => checkpoint(&mut file, "MULTILINGUAL")?,
        _ if name.ends_with(".dll") => {
            file.rewind()?;
            crate::verify::native(&mut file, name)?;
        }
        _ => {}
    }
    Ok(())
}

fn registry_licenses(folder: &Path, name: &str, license: &str) -> Result<Vec<&'static str>> {
    let mut files = match license {
        "Apache-2.0" | "ISC" | "Zlib" => vec!["LICENSE"],
        "CC0-1.0 OR MIT-0 OR Apache-2.0" => vec!["LICENSE-MIT0"],
        "Apache-2.0 OR BSL-1.0" => vec!["LICENSE-APACHE"],
        "MIT OR Apache-2.0 OR LGPL-2.1-or-later" if name == "r-efi" => vec!["AUTHORS"],
        s if (s
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|t| t == "MIT")
            && !s.contains("AND"))
            || s == "(MIT OR Apache-2.0) AND Unicode-3.0" =>
        {
            let primary = ["LICENSE-MIT", "LICENSE-MIT.md", "LICENSE", "LICENSE.md"]
                .into_iter()
                .find(|file| folder.join(file).is_file())
                .ok_or_else(|| format!("Missing MIT notice for {name}"))?;
            let mut list = vec![primary];
            if s.contains("Unicode-3.0") {
                list.push("LICENSE-UNICODE");
            }
            list
        }
        _ => return Err(format!("Review license for {name}: {license}").into()),
    };
    if name == "onig_sys" {
        files.push("oniguruma/COPYING");
    }
    if folder.join("NOTICE").is_file() {
        files.push("NOTICE");
    }
    Ok(files)
}

fn field<'a>(crate_info: &'a Value, key: &str) -> Result<&'a str> {
    crate_info[key]
        .as_str()
        .ok_or_else(|| format!("Missing Cargo property {key}").into())
}

fn crate_notices(windows: &Path, veya: &Path, directory: &Path) -> Result<()> {
    let mut packages = BTreeMap::new();
    for manifest in [
        windows.join("Executor/Cargo.toml"),
        windows.join("Native/Cargo.toml"),
        veya.join("veya-rust/Cargo.toml"),
    ] {
        let output = Command::new("cargo")
            .args([
                "metadata",
                "--locked",
                "--offline",
                "--format-version",
                "1",
                "--filter-platform",
                "x86_64-pc-windows-msvc",
                "--manifest-path",
            ])
            .arg(&manifest)
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "Cargo metadata failed for {}: {}",
                manifest.display(),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        let graph: Value = serde_json::from_slice(&output.stdout)?;
        for package in graph["packages"]
            .as_array()
            .ok_or("Missing Cargo package list")?
        {
            packages.insert(field(package, "id")?.to_owned(), package.clone());
        }
    }

    let mut out = File::create_new(directory.join("Rust-crates.txt"))?;
    let laya = Regex::new(
        r"^git\+https://github\.com/NandhaKishorM/laya(?:\.git)?\?rev=([0-9a-f]{40})#([0-9a-f]{40})$",
    )?;
    for package in packages.values() {
        let name = field(package, "name")?;
        let source = package["source"].as_str().unwrap_or_default();
        if source.is_empty() && matches!(name, "glide-native" | "glide-executor") {
            continue;
        }
        let version = field(package, "version")?;
        let license = field(package, "license")?;
        let dir = Path::new(field(package, "manifest_path")?)
            .parent()
            .ok_or("Missing package folder")?;
        writeln!(out, "{name} {version} - {license}")?;
        let files = if name == "veya-core" && source.is_empty() && license == "Apache-2.0" {
            if version != crate::VEYA_VERSION {
                return Err(
                    format!("Expected Veya {}, found {version}", crate::VEYA_VERSION).into(),
                );
            }
            writeln!(
                out,
                "https://github.com/tgundhus/Veya/tree/v{version}/veya-rust"
            )?;
            vec!["../LICENSE"]
        } else if name == "laya-onnx" && license == "Apache-2.0" {
            let rev = laya
                .captures(source)
                .ok_or("Review the Laya dependency source")?;
            if rev[1] != rev[2] {
                return Err("Laya revision mismatch".into());
            }
            writeln!(
                out,
                "https://github.com/NandhaKishorM/laya/tree/{}/laya-rust",
                &rev[2]
            )?;
            vec!["../LICENSE"]
        } else if source.starts_with("registry+") {
            writeln!(out, "https://crates.io/crates/{name}/{version}")?;
            registry_licenses(dir, name, license)?
        } else {
            return Err(format!("Review package source for {name}").into());
        };
        for file in files {
            let data =
                fs::read(dir.join(file)).map_err(|e| format!("Missing {name}/{file}: {e}"))?;
            writeln!(out, "{}", String::from_utf8_lossy(&data))?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn std_notices(directory: &Path) -> Result<()> {
    let root = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()?;
    if !root.status.success() {
        return Err("Could not locate the Rust toolchain".into());
    }
    let docs = Path::new(std::str::from_utf8(&root.stdout)?.trim()).join("share/doc/rust");
    let html = fs::read_to_string(docs.join("COPYRIGHT-library.html"))?;
    let text = Regex::new(r"<[^>]+>")?.replace_all(&html, "");
    let decoded = Regex::new(r"&(#x[0-9A-Fa-f]+|#[0-9]+|lt|gt|amp|quot|apos);")?.replace_all(
        &text,
        |c: &regex::Captures<'_>| match &c[1] {
            "lt" => "<".into(),
            "gt" => ">".into(),
            "amp" => "&".into(),
            "quot" => "\"".into(),
            "apos" => "'".into(),
            number => {
                let (s, base) = number
                    .strip_prefix("#x")
                    .map_or((&number[1..], 10), |n| (n, 16));
                u32::from_str_radix(s, base)
                    .ok()
                    .and_then(char::from_u32)
                    .map_or_else(|| c[0].to_string(), |ch| ch.to_string())
            }
        },
    );
    fs::write(directory.join("Rust-library.txt"), decoded.as_bytes())?;
    for id in [
        "Apache-2.0",
        "Unicode-3.0",
        "GCC-exception-3.1",
        "GPL-3.0-or-later",
    ] {
        let output = id.trim_end_matches("-or-later");
        fs::copy(
            docs.join(format!("licenses/{id}.txt")),
            directory.join(format!("{output}.txt")),
        )?;
    }
    Ok(())
}

fn notices(root: &Path, windows: &Path, veya: &Path) -> Result<()> {
    let dir = root.join("Notices");
    fs::copy(
        windows
            .parent()
            .ok_or("Missing Clicky root")?
            .join("LICENSE"),
        dir.join("Clicky-LICENSE.txt"),
    )?;
    let mut packages = File::create_new(dir.join("Packages.txt"))?;
    writeln!(
        packages,
        "Windows x64 native libraries
Microsoft.ML.OnnxRuntime 1.30.0 (CPU)
https://www.nuget.org/packages/Microsoft.ML.OnnxRuntime/1.30.0
Vosk 0.3.38
https://www.nuget.org/packages/Vosk/0.3.38
Whisper.net.Runtime 1.9.1 (CPU)
https://www.nuget.org/packages/Whisper.net.Runtime/1.9.1"
    )?;
    if root.join(VULKAN_DIR).is_dir() {
        writeln!(
            packages,
            "{VULKAN_PACKAGE}\nhttps://www.nuget.org/packages/Whisper.net.Runtime.Vulkan/1.9.1"
        )?;
    }
    writeln!(packages, "\nMicrosoft Visual C++ Runtime")?;
    // These exact files are pinned in BASE. Review the version when updating pins.
    for (name, _) in BASE.iter().filter(|(n, _)| n.ends_with(".dll")) {
        writeln!(packages, "{name} 14.44.35211.0")?;
    }
    fs::write(
        dir.join("README.txt"),
        "Glide for Windows

Clicky is distributed under the MIT license in Clicky-LICENSE.txt.
https://github.com/tgundhus/clicky

Packages.txt lists native library versions. Rust-crates.txt covers the Windows
app, executor and Veya worker, including Laya and the Oniguruma notice.
Rust-library.txt covers the Rust standard library.
https://github.com/tgundhus/Veya
https://github.com/rust-lang/rust

Included Veya checkpoints have separate notices beside their model archives.
Downloaded reply voices and Meeting Assistant include their model notices
and licenses in their installed directories.

ONNX Runtime uses ONNX-LICENSE.txt and ONNX-ThirdPartyNotices.txt.
https://github.com/microsoft/onnxruntime

The Whisper.net CPU runtime and optional Vulkan runtime use
Whisper.net-LICENSE.txt. The Whisper models, whisper.cpp and ggml use MIT.txt.
https://github.com/sandrohanea/whisper.net
https://github.com/openai/whisper
https://github.com/ggml-org/whisper.cpp
https://github.com/ggml-org/ggml

Vosk, Kaldi, OpenFst and vosk-model-small-en-us-0.15 use Apache-2.0.txt.
See OpenBLAS-LAPACK.txt for the numerical libraries. The MinGW and GNU
runtime notices are in libwinpthread.txt, GPL-3.0.txt and GCC-exception-3.1.txt.
https://github.com/alphacep/vosk-api
https://github.com/kaldi-asr/kaldi
https://www.openfst.org/
https://gcc.gnu.org/onlinedocs/libstdc++/manual/license.html

Microsoft Visual C++ Runtime 2015-2022 for x64 supplies VC143 C++ runtime
and OpenMP libraries. Copyright Microsoft Corporation. All rights reserved.
https://visualstudio.microsoft.com/license-terms/vs2022-cruntime/
",
    )?;
    crate_notices(windows, veya, &dir)?;
    std_notices(&dir)
}

// Publish a complete, newly-created sibling. Failure must never partially
// replace an existing dependency cache or inject files into an old runtime.
fn publish(target: &Path, fill: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    if !crate::project_path(target) || target.try_exists()? {
        return Err(format!("Choose a new project subdirectory: {}", target.display()).into());
    }
    let parent = target.parent().ok_or("Missing staging parent")?;
    fs::create_dir_all(parent)?;
    if !plain(parent)?.is_dir() {
        return Err("Expected a project folder".into());
    }
    let parent = parent.canonicalize()?;
    let temp = parent.join(crate::temporary_name());
    fs::create_dir(&temp)?;
    let result = fill(&temp).and_then(|()| {
        if !plain(&temp)?.is_dir()
            || temp.canonicalize()? != temp
            || target.parent().unwrap().canonicalize()? != parent
            || target.try_exists()?
        {
            return Err("Staging destination changed while packaging".into());
        }
        fs::rename(&temp, target)?;
        Ok(())
    });
    if result.is_err()
        && plain(&temp).is_ok_and(|m| m.is_dir())
        && temp.canonicalize().is_ok_and(|p| p == temp)
    {
        let _ = fs::remove_dir_all(&temp);
    }
    result
}

pub fn import(archive: &Path, deps: &Path, models: &str) -> Result<()> {
    let mut zip = ZipArchive::new(read_locked(archive)?)?;
    if zip.has_duplicate_names() || zip.has_overlapping_entries()? {
        return Err("Duplicate or overlapping entries in the release archive".into());
    }
    let prefix = format!("Glide/runtime/{VULKAN_DIR}");
    let vulkan = zip
        .file_names_raw()
        .any(|n| n.starts_with(prefix.as_bytes()));
    let selected = selected_pins(models, vulkan)?;
    // The archive is never executed or extracted by path. Only trusted,
    // predefined names and byte-identical, pinned contents can reach the cache.
    publish(deps, |temp| {
        for (name, pin) in selected {
            let part = zip
                .by_name(&format!("Glide/runtime/{name}"))
                .map_err(|e| format!("Cannot import {name}: {e}"))?;
            let len = part.size();
            copy(temp, &name, part, len, &pin)?;
        }
        Ok(())
    })
}

pub fn stage(runtime: &Path, windows: &Path, veya: &Path, deps: &Path, models: &str) -> Result<()> {
    if !deps.is_absolute() || !plain(deps)?.is_dir() {
        return Err("Choose an absolute path to the local dependency folder".into());
    }
    check_cache(deps, deps, &pins("Bilingual")?)?;
    let cache = deps.canonicalize()?;
    let selected = selected_pins(models, cache.join(VULKAN_DIR).try_exists()?)?;
    let parent = runtime.parent().ok_or("Missing runtime parent")?;
    if parent.canonicalize()?.starts_with(&cache) {
        return Err("Choose a runtime stage outside of the dependency folder".into());
    }
    publish(runtime, |temp| {
        for (name, pin) in selected {
            let src =
                read_locked(&cache.join(&name)).map_err(|e| format!("Cannot read {name}: {e}"))?;
            let len = src.metadata()?.len();
            copy(temp, &name, src, len, &pin)?;
        }
        notices(temp, windows, veya)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_pins_and_model_tiers_agree() {
        let minimal = selected_pins("None", false).unwrap();
        let english = selected_pins("English", false).unwrap();
        let all = selected_pins("Bilingual", false).unwrap();
        assert_eq!((minimal.len(), english.len(), all.len()), (20, 22, 24));
        assert!(minimal.contains_key("runtimes/win-x64/whisper.dll"));
        assert!(minimal.contains_key("libvosk.dll"));
        assert!(minimal.contains_key("onnxruntime.dll"));
        for (name, pin) in &minimal {
            assert_eq!(english.get(name), Some(pin));
        }
        for (name, pin) in &english {
            assert_eq!(all.get(name), Some(pin));
        }
        assert!(all.contains_key("veya-multilingual-int8.zip"));
        assert!(pins("unknown").is_err());
    }

    #[test]
    fn vulkan_adds_a_separate_pinned_runtime_to_every_tier() {
        for tier in ["None", "English", "Bilingual"] {
            let cpu = selected_pins(tier, false).unwrap();
            let both = selected_pins(tier, true).unwrap();
            assert_eq!(both.len(), cpu.len() + VULKAN.len());
            for name in VULKAN {
                let key = format!("{VULKAN_DIR}{name}");
                assert!(!cpu.contains_key(&key));
                assert_ne!(both.get(&key), cpu.get(&format!("runtimes/win-x64/{name}")));
            }
        }
    }

    #[test]
    fn size_and_hash_both_must_match() {
        let bytes = b"hello";
        let pin = format!("{:X}", Sha256::digest(bytes));
        for (size, correct) in [(4, false), (5, true), (6, false)] {
            assert_eq!(
                transfer(&bytes[..], std::io::sink(), size, &pin, "test").is_ok(),
                correct
            );
        }
        assert!(transfer(&b"other"[..], std::io::sink(), 5, &pin, "test").is_err());
    }
}
