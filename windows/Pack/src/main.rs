//! Build and verify the native Glide distribution. All build inputs are local.
mod build;
mod export;
mod runtime;
mod signature;
mod verify;

use sha2::{Digest, Sha256};
use signature::Publisher;
use std::{
    env,
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
    process,
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const INSTALLER: &str = "Glide-Native-Setup-x64.exe";
const RELEASE: &str = "Glide-Windows-x64.zip";
const VEYA_VERSION: &str = include_str!("../../VEYA_VERSION").trim_ascii();
const HELP: &str = "\
glide-pack prepare [build options] [--with-installer]
glide-pack prepare [build options] --signed-helpers DIR --require-signed CERT_SHA256
glide-pack installer --bundle DIR --require-signed CERT_SHA256
glide-pack release [build options] [--with-installer] [--output DIR]
glide-pack export --bundle DIR [--with-installer] [--output DIR] [--require-signed CERT_SHA256]
glide-pack import --import ZIP --deps NEW_DIR [--models Bilingual|English|None]
glide-pack pins [--models Bilingual|English|None]
glide-pack verify (--bundle DIR | --archive ZIP) [--with-installer] [--check-model]
                  [--require-signed CERT_SHA256]

Build options: --stage DIR --veya-root DIR --deps DIR --import ZIP
               --models Bilingual|English|None --target DIR --worker-target DIR

Run from the source checkout. Use an unused staging folder and a verified
local dependency cache. Only verify trusted local builds, as verification
executes the staged Glide binary. Release and export verify real inference.
Install Veya English or set CLICKY_VEYA_MODEL to an extracted English model.
Keep the CPU runtime in runtimes/win-x64. The optional runtimes/vulkan-win-x64
folder must contain all five Vulkan DLLs listed by pins.

Unsigned builds and one-step release are for private testing. For distribution,
prepare once, externally sign both helper copies in Glide/runtime, then prepare
in a new stage with --signed-helpers pointing to that runtime. Use the same
Cargo targets. Sign Glide.exe before running installer, then sign the resulting
Setup in the bundle before export. Use --require-signed at every signed step
with the trusted leaf certificate's SHA-256 fingerprint (64 hex digits).
Windows must have current chain and revocation data cached locally.";

struct Options {
    windows: PathBuf,
    veya: PathBuf,
    deps: PathBuf,
    models: String,
    import: Option<PathBuf>,
    target: PathBuf,
    worker_target: PathBuf,
    signed_helpers: Option<PathBuf>,
    publisher: Option<Publisher>,
    stage: PathBuf,
    output: PathBuf,
    bundle: Option<PathBuf>,
    archive: Option<PathBuf>,
    installer: bool,
    check_model: bool,
}

fn temporary_name() -> String {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("pack-{}-{}", process::id(), stamp.as_nanos())
}

fn project_path(path: &Path) -> bool {
    path.is_absolute()
        && !path.components().any(|c| c == Component::ParentDir)
        && path
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .count()
            >= 2
}

impl Options {
    fn parse(mode: &str, mut args: impl Iterator<Item = String>) -> Result<Self> {
        let windows = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let root = windows.parent().unwrap();
        let cache = root.join(".tmp/glide-pack");
        let mut opts = Self {
            veya: root.parent().unwrap().join("Laya-Pro"),
            deps: cache.join("deps"),
            models: "Bilingual".into(),
            import: None,
            target: cache.join("target"),
            worker_target: cache.join("worker"),
            signed_helpers: None,
            publisher: None,
            stage: cache.join(temporary_name()),
            output: root.join("releases/Glide-rc7"),
            bundle: None,
            archive: None,
            installer: false,
            check_model: false,
            windows,
        };
        let build = matches!(mode, "prepare" | "release");
        let mut seen = std::collections::HashSet::new();
        while let Some(flag) = args.next() {
            if !seen.insert(flag.clone()) {
                return Err(format!("Duplicate option {flag}").into());
            }
            let mut value = || {
                args.next()
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
                    .ok_or_else(|| format!("Expected a value after {flag}"))
            };
            let mut path = || -> Result<PathBuf> {
                let path = std::path::absolute(value()?)?;
                if !project_path(&path) {
                    return Err(format!("Choose a project subdirectory for {flag}").into());
                }
                Ok(path)
            };
            match flag.as_str() {
                "--stage" if build => opts.stage = path()?,
                "--veya-root" if build => opts.veya = path()?,
                "--target" if build => opts.target = path()?,
                "--worker-target" if build => opts.worker_target = path()?,
                "--signed-helpers" if mode == "prepare" => opts.signed_helpers = Some(path()?),
                "--require-signed"
                    if matches!(mode, "prepare" | "export" | "installer" | "verify") =>
                {
                    opts.publisher = Some(Publisher::parse(&value()?)?);
                }
                "--deps" if build || mode == "import" => opts.deps = path()?,
                "--import" if build || mode == "import" => opts.import = Some(path()?),
                "--models" if build || matches!(mode, "import" | "pins") => {
                    opts.models = value()?;
                    if !matches!(opts.models.as_str(), "Bilingual" | "English" | "None") {
                        return Err("Expected Bilingual, English or None".into());
                    }
                }
                "--with-installer" if build || matches!(mode, "verify" | "export") => {
                    opts.installer = true
                }
                "--check-model" if mode == "verify" => opts.check_model = true,
                "--output" if matches!(mode, "release" | "export") => opts.output = path()?,
                "--bundle" if matches!(mode, "verify" | "export" | "installer") => {
                    opts.bundle = Some(path()?)
                }
                "--archive" if mode == "verify" => opts.archive = Some(path()?),
                _ => return Err(format!("Unexpected option {flag} for {mode}\n{HELP}").into()),
            }
        }
        if mode == "prepare" && opts.publisher.is_some() != opts.signed_helpers.is_some() {
            return Err(
                "Use --signed-helpers DIR and --require-signed CERT_SHA256 together".into(),
            );
        }
        if mode == "prepare" && opts.publisher.is_some() && opts.installer {
            return Err("Sign Glide.exe first, then run the installer command".into());
        }
        if mode == "installer" && opts.publisher.is_none() {
            return Err("The installer command requires --require-signed CERT_SHA256".into());
        }
        Ok(opts)
    }
}

fn sha256(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:X}", hash.finalize()))
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    match mode.as_str() {
        "--help" | "-h" | "" => {
            println!("{HELP}");
            return Ok(());
        }
        "prepare" | "release" | "verify" | "export" | "installer" | "import" | "pins" => {}
        _ => return Err(HELP.into()),
    }
    let opts = Options::parse(&mode, args)?;
    if mode == "pins" {
        for (name, hash) in runtime::pins(&opts.models)? {
            println!("{hash}  {name}");
        }
        return Ok(());
    }
    if let Some(source) = &opts.import {
        runtime::import(source, &opts.deps, &opts.models)?;
        println!("Imported dependencies to {}", opts.deps.display());
    }
    if mode == "import" {
        return opts.import.ok_or("Specify --import ZIP".into()).map(|_| ());
    }
    let publisher = opts.publisher.as_ref();
    if publisher.is_none() {
        eprintln!("Private test build. Publisher signatures are not required.");
    }
    if mode == "verify" {
        match (&opts.archive, &opts.bundle) {
            (Some(zip), None) => verify::release(zip, opts.installer, opts.check_model, publisher)?,
            (None, Some(bundle)) => {
                verify::bundle(bundle, opts.installer, opts.check_model, publisher)?;
            }
            _ => return Err("Specify either --bundle DIR or --archive ZIP".into()),
        }
        println!("Glide verified.");
        return Ok(());
    }
    let (bundle, expected_signer) = if matches!(mode.as_str(), "export" | "installer") {
        let bundle = opts.bundle.clone().ok_or("Specify --bundle DIR")?;
        if mode == "installer" && bundle.join(INSTALLER).try_exists()? {
            return Err("Installer already exists. Choose a fresh bundle".into());
        }
        (bundle, publisher)
    } else {
        // The freshly compiled shell must pass its pin checks before external signing.
        (build::prepare(&opts)?, None)
    };
    let verified = verify::bundle(
        &bundle,
        opts.installer && expected_signer.is_some(),
        false,
        expected_signer,
    )?;
    if mode == "installer"
        || (opts.installer && publisher.is_none() && !bundle.join(INSTALLER).is_file())
    {
        let setup = opts.stage.join("setup");
        fs::create_dir_all(&opts.stage)?;
        // Inno expands wildcards. Give it only the validated private copy.
        // The model ZIPs are external files beside Setup on the portable medium.
        build::installer(&opts.windows, &verified.app(), &bundle, &setup)?;
    }
    drop(verified);
    println!("Glide for Windows x64 in {}", bundle.display());
    if matches!(mode.as_str(), "export" | "release") {
        export::package(&bundle, &opts.output, opts.installer, publisher)?;
    } else if publisher.is_some() {
        let file = if mode == "installer" {
            INSTALLER
        } else {
            "Glide.exe"
        };
        println!(
            "Awaiting external signature on {}",
            bundle.join(file).display()
        );
    }
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("glide-pack: {err}");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_scoped_to_the_command() {
        for (mode, raw) in [
            ("verify", "--target target"),
            ("prepare", "--models bogus"),
            ("export", "--bundle --output"),
            ("release", "--models None --models English"),
        ] {
            assert!(Options::parse(mode, raw.split_whitespace().map(str::to_owned)).is_err());
        }
    }

    #[test]
    fn signed_releases_require_the_complete_staged_workflow() {
        let pin = "12".repeat(32);
        let parse =
            |mode: &str, raw: &str| Options::parse(mode, raw.split_whitespace().map(str::to_owned));
        let gate = format!("--require-signed {pin}");
        let helpers = format!("--signed-helpers signed {gate}");
        assert!(parse("prepare", &helpers).is_ok());
        assert!(parse("prepare", &format!("{helpers} --with-installer")).is_err());
        assert!(parse("prepare", "--signed-helpers signed").is_err());
        assert!(parse("prepare", &gate).is_err());
        assert!(parse("release", &gate).is_err());
        assert!(parse("installer", "--bundle bundle").is_err());
        for mode in ["installer", "export", "verify"] {
            assert!(
                parse(mode, &format!("--bundle bundle {gate}"))
                    .unwrap()
                    .publisher
                    .is_some()
            );
            assert!(parse(mode, "--require-signed").is_err());
            assert!(parse(mode, "--require-signed abc").is_err());
            assert!(parse(mode, &format!("{gate} {gate}")).is_err());
        }
    }

    #[test]
    fn root_paths_are_rejected() {
        let dir = std::env::current_dir().unwrap();
        let root = dir.ancestors().last().unwrap();
        assert!(!project_path(root));
        assert!(!project_path(&root.join("work")));
        assert!(project_path(&root.join("project/.tmp")));
    }
}
