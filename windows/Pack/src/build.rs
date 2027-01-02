use crate::{INSTALLER, Options, Result, runtime, sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn run(cmd: &mut Command) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let status = cmd.status()?;
    if !status.success() {
        return Err(format!("{:?} failed with {status}", cmd.get_program()).into());
    }
    Ok(())
}

// Setup uses the numeric version to distinguish upgrades from rollbacks.
pub(super) fn check_version() -> Result<[u16; 4]> {
    let version = env!("CARGO_PKG_VERSION");
    let native = include_str!("../../Native/Cargo.toml");
    let resource = include_str!("../../Native/Glide.rc");
    let guide = include_str!("../../Native/START HERE.txt");
    let numbers = resource
        .lines()
        .find_map(|s| s.strip_prefix("FILEVERSION "))
        .ok_or("Missing FILEVERSION")?;
    let components: [u16; 4] = numbers
        .split(',')
        .map(str::parse::<u16>)
        .collect::<std::result::Result<Vec<_>, _>>()?
        .try_into()
        .map_err(|_| "Expected four version components")?;
    let numeric = numbers.replace(',', ".");
    if !native
        .lines()
        .any(|line| line == format!("version = \"{version}\""))
        || !resource
            .lines()
            .any(|line| line.trim() == format!("VALUE \"ProductVersion\", \"{version}\""))
        || !resource
            .lines()
            .any(|line| line == format!("PRODUCTVERSION {numbers}"))
        || !resource
            .lines()
            .any(|line| line.trim() == format!("VALUE \"FileVersion\", \"{numeric}\""))
        || !numeric.starts_with(&format!("{}.", version.split('-').next().unwrap()))
        || !guide.contains(&format!("Veya {}", crate::VEYA_VERSION))
        || !guide
            .lines()
            .next()
            .unwrap_or_default()
            .ends_with(&version.replace("-rc.", " RC "))
    {
        return Err(
            "Version mismatch between Glide, Setup, the quick guide and the packager".into(),
        );
    }
    Ok(components)
}

fn check_model_pins(script: &str) -> Result<()> {
    let pins = runtime::pins("Bilingual")?;
    for (key, filename) in [
        ("EnglishZip", "veya-english-int8.zip"),
        ("EnglishNotice", "VEYA-NOTICE.txt"),
        ("MultiZip", "veya-multilingual-int8.zip"),
        ("MultiNotice", "VEYA-LANGUAGES-NOTICE.txt"),
    ] {
        let hash = pins.get(filename).ok_or("Missing offline model pin")?;
        let definition = format!("#define {key} \"{hash}\"");
        let source = format!("Source: \"{{src}}\\runtime\\{filename}\";");
        let check = format!("Hash: \"{{#{key}}}\";");
        if !script.lines().any(|line| line == definition)
            || !script
                .lines()
                .any(|line| line.starts_with(&source) && line.contains(&check))
        {
            return Err(format!("Stale installer pin for {filename}").into());
        }
    }
    Ok(())
}

#[test]
fn release_inputs_agree() {
    check_version().unwrap();
}

#[test]
fn installer_must_use_the_pinned_offline_packs() {
    let script = include_str!("../../Installer/GlideNative.iss");
    check_model_pins(script).unwrap();
    for key in ["EnglishZip", "EnglishNotice", "MultiZip", "MultiNotice"] {
        let stale = script.replace(&format!("#define {key} "), &format!("#define {key} 0"));
        assert!(check_model_pins(&stale).is_err());
        assert!(check_model_pins(&script.replace(&format!("{{#{key}}}"), "")).is_err());
    }
}

fn resource_compiler() -> Result<PathBuf> {
    let kits = PathBuf::from(env::var_os("ProgramFiles(x86)").ok_or("Windows SDK required")?)
        .join("Windows Kits/10/bin");
    fs::read_dir(kits)?
        .filter_map(|item| {
            let item = item.ok()?;
            let version = item
                .file_name()
                .to_str()?
                .split('.')
                .map(str::parse::<u32>)
                .collect::<std::result::Result<Vec<_>, _>>()
                .ok()?;
            let rc = item.path().join("x64/rc.exe");
            rc.is_file().then_some((version, rc))
        })
        .max()
        .map(|(_, rc)| rc)
        .ok_or_else(|| "Install the Windows 10 or 11 SDK".into())
}

fn rustflags(opts: &Options) -> Result<String> {
    let home = PathBuf::from(env::var_os("USERPROFILE").ok_or("Missing USERPROFILE")?);
    let cargo = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"));
    let compiler = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()?;
    if !compiler.status.success() {
        return Err("Cannot identify Rust sysroot".into());
    }
    let sysroot = PathBuf::from(String::from_utf8(compiler.stdout)?.trim());
    Ok([
        (opts.windows.parent().unwrap(), "glide"),
        (&opts.veya, "veya"),
        (&cargo, "cargo"),
        (&sysroot, "rust"),
    ]
    .into_iter()
    .map(|(path, to)| format!("--remap-path-prefix={}=/{to}", path.display()))
    .collect::<Vec<_>>()
    .join("\x1f"))
}

fn cargo(dir: &Path, target: &Path, bin: &str, flags: &str, link: bool) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(dir)
        .env("CARGO_ENCODED_RUSTFLAGS", flags)
        .arg(if link { "rustc" } else { "build" })
        .args(["--locked", "--release", "--offline", "--target-dir"])
        .arg(target)
        .args(["--bin", bin]);
    cmd
}

pub(super) fn prepare(opts: &Options) -> Result<PathBuf> {
    if !cfg!(all(windows, target_arch = "x86_64", target_env = "msvc")) {
        return Err("Prepare Glide on Windows with the x64 MSVC toolchain".into());
    }
    check_version()?;
    let rc = resource_compiler()?;
    let flags = rustflags(opts)?;
    let bundle = opts.stage.join("Glide");
    let runtime = bundle.join("runtime");
    let resource = opts.stage.join("Glide.res");
    fs::create_dir_all(&opts.stage)?;
    if fs::read_dir(&opts.stage)?.next().is_some() {
        return Err("Choose an empty stage directory".into());
    }
    fs::create_dir(&bundle)?;
    runtime::stage(
        &runtime,
        &opts.windows,
        &opts.veya,
        &opts.deps,
        &opts.models,
    )?;
    let helper = |name: &str, dir: PathBuf, target: &Path| -> Result<String> {
        run(&mut cargo(&dir, target, name, &flags, false))?;
        let file = format!("{name}.exe");
        let built = target.join("release").join(&file);
        let staged = runtime.join(&file);
        match (&opts.publisher, &opts.signed_helpers) {
            (Some(publisher), Some(signed)) => {
                publisher.stage_helper(&built, &signed.join(&file), &staged)
            }
            (None, None) => {
                fs::copy(built, &staged)?;
                sha256(&staged)
            }
            _ => Err("Missing signed helpers or publisher certificate fingerprint".into()),
        }
    };
    let worker = helper(
        "veya-worker",
        opts.veya.join("veya-rust"),
        &opts.worker_target,
    )?;
    let executor = helper(
        "glide-executor",
        opts.windows.join("Executor"),
        &opts.target,
    )?;

    let native = opts.windows.join("Native");
    run(Command::new(rc)
        .current_dir(&native)
        .args(["/nologo", "/fo"])
        .arg(&resource)
        .arg("Glide.rc"))?;
    run(cargo(&native, &opts.target, "glide-native", &flags, true)
        .env("GLIDE_EXECUTOR_HASH", executor)
        .env("GLIDE_WORKER_HASH", worker)
        .args(["--", "-C"])
        .arg(format!("link-arg={}", resource.display()))
        .args(["-C", "strip=symbols"]))?;

    let app = opts.target.join("release/glide-native.exe");
    let home = format!(r"{}\", env::var("USERPROFILE")?).to_lowercase();
    if String::from_utf8_lossy(&fs::read(&app)?)
        .replace('/', r"\")
        .to_lowercase()
        .contains(&home)
    {
        return Err("Developer path in native executable".into());
    }
    fs::copy(app, bundle.join("Glide.exe"))?;
    fs::copy(native.join("assets/Glide.ico"), bundle.join("Glide.ico"))?;
    fs::copy(native.join("START HERE.txt"), bundle.join("START HERE.txt"))?;
    fs::copy(
        runtime.join("vcruntime140.dll"),
        bundle.join("vcruntime140.dll"),
    )?;
    Ok(bundle)
}

pub(super) fn installer(windows: &Path, payload: &Path, bundle: &Path, setup: &Path) -> Result<()> {
    let script = windows.join("Installer/GlideNative.iss");
    check_model_pins(&fs::read_to_string(&script)?)?;
    let compiler = ["LOCALAPPDATA", "ProgramFiles(x86)", "ProgramFiles"]
        .into_iter()
        .filter_map(|name| {
            let mut dir = PathBuf::from(env::var_os(name)?);
            if name == "LOCALAPPDATA" {
                dir.push("Programs");
            }
            Some(dir.join("Inno Setup 6/ISCC.exe"))
        })
        .find(|path| path.is_file())
        .ok_or("Install Inno Setup 6.5 or later to package Glide")?;
    fs::create_dir(setup)?;
    run(Command::new(compiler)
        .arg("/Q")
        .arg(format!("/DSourceFolder={}", payload.display()))
        .arg(format!("/O{}", setup.display()))
        .arg(script))?;
    let built = setup.join(INSTALLER);
    if fs::read_dir(setup)?.count() != 1 || !built.is_file() || built.metadata()?.len() == 0 {
        return Err("Expected one standalone native installer".into());
    }
    crate::verify::check_file_version(&built, check_version()?)?;
    let hash = sha256(&built)?;
    fs::write(
        setup.join(format!("{INSTALLER}.sha256")),
        format!("{hash}  {INSTALLER}\n"),
    )?;
    let destination = bundle.join(INSTALLER);
    let mut output = fs::File::create_new(&destination)?;
    std::io::copy(&mut fs::File::open(&built)?, &mut output)?;
    drop(output);
    if sha256(&destination)? != hash {
        return Err("Installer copy mismatch".into());
    }
    Ok(())
}
