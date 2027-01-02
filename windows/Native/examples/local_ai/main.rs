#![windows_subsystem = "windows"]

mod assets;
mod dialog;
mod hardware;
mod server;

use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env, fs,
    io::{self, Write},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    process::{self, Command, ExitCode},
    ptr::null_mut,
    time::Instant,
};
use windows_sys::{
    Win32::UI::WindowsAndMessaging::{FindWindowW, MB_ICONERROR, MessageBoxW},
    Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{INFINITE, WaitForMultipleObjects},
    },
    core::w,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub mode: String,
    pub gpu_index: Option<u32>,
    pub reserve_mib: u32,
    pub threads: Option<usize>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            mode: "auto".into(),
            gpu_index: None,
            reserve_mib: 1024,
            threads: None,
        }
    }
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn config(bytes: Option<&[u8]>) -> io::Result<Config> {
    let Some(data) = bytes else {
        return Ok(Config::default());
    };
    let cfg: Config = serde_json::from_slice(data)?;
    if !matches!(cfg.mode.as_str(), "auto" | "cuda" | "cpu")
        || cfg.reserve_mib > 65536
        || cfg.threads.is_some_and(|n| !(1..=256).contains(&n))
    {
        return Err(io::Error::other(
            "Invalid hardware preferences in settings.json.",
        ));
    }
    Ok(cfg)
}

fn save(path: &Path, old: Option<&[u8]>, updated: &Config) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", process::id()));
    let mut file = fs::File::create_new(&temp)?;
    let result = (|| {
        file.write_all(&serde_json::to_vec_pretty(updated)?)?;
        file.sync_all()?;
        drop(file);
        if read(path)?.as_deref() != old {
            return Err(io::Error::other(
                "Hardware settings changed. Reopen settings and try again.",
            ));
        }
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

// Read only the selection, never edit Glide's profile or pass it to the server.
#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Provider {
    client: String,
    local_endpoint: String,
    local_model: String,
}
fn selected() -> io::Result<bool> {
    let root =
        env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other("Local app data missing"))?;
    let Some(bytes) = read(&PathBuf::from(root).join("Clicky/glide.json"))? else {
        return Ok(false);
    };
    matches_provider(&bytes)
}
fn matches_provider(bytes: &[u8]) -> io::Result<bool> {
    let p: Provider = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))?;
    Ok(p.client == "server"
        && p.local_endpoint == format!("http://{}/v1/chat/completions", server::ADDRESS)
        && p.local_model == server::ALIAS)
}

fn launch_glide(root: &Path, folder: &str) -> io::Result<process::Child> {
    let dir = root.parent().unwrap().join(folder);
    Command::new(dir.join("Glide.exe")).current_dir(dir).spawn()
}

fn run(root: &Path, arg: &str) -> io::Result<()> {
    let start = Instant::now();
    let folder = match arg {
        "" => "Glide Native",
        "--preview" => "Glide Preview",
        "--release" => "Glide Release",
        "--check" | "--settings" => "",
        _ => {
            return Err(io::Error::other(
                "Use --settings, --release, --preview or --check, or launch without arguments.",
            ));
        }
    };
    if !folder.is_empty() {
        // SAFETY: The class is a static string. Glide's own singleton handling
        // brings the bar back on repeated launches without reloading the model.
        let running =
            unsafe { !FindWindowW(w!("Glide.Native.CommandBar"), std::ptr::null()).is_null() };
        if running || !selected()? {
            launch_glide(root, folder)?.wait()?;
            return Ok(());
        }
    }
    let settings = root.join("settings.json");
    let before = read(&settings)?;
    let cfg = config(before.as_deref())?;
    if arg == "--settings" {
        if let Some(next) = dialog::edit(&cfg).map_err(io::Error::other)? {
            save(&settings, before.as_deref(), &next)?;
        }
        return Ok(());
    }
    let mut plan = hardware::detect(&cfg.mode, cfg.gpu_index, cfg.reserve_mib, cfg.threads)
        .map_err(io::Error::other)?;
    assets::verify(root).map_err(io::Error::other)?;
    let server = server::launch(root, &mut plan)?;
    let mut status = json!({
        "model":server::ALIAS,"device":if plan.gpu.is_some(){"cuda"}else{"cpu"},
        "gpu":plan.gpu.as_ref().map(|g|&g.name),"index":plan.gpu.as_ref().map(|g|g.index),
        "free_mib_before_load":plan.gpu.as_ref().map(|g|g.free_mib),
        "gpu_layers":if plan.gpu.is_some(){29}else{0},"threads":plan.threads,
        "ready_ms":start.elapsed().as_millis(),"server":server.child.id(),
    });
    let path = root.join("status.json");
    if arg == "--check" {
        drop(server);
        status["state"] = json!("checked and stopped");
        return fs::write(path, serde_json::to_vec_pretty(&status)?);
    }
    if !selected()? {
        return Err(io::Error::other(
            "Glide provider changed during startup. Launch again.",
        ));
    }
    let glide = launch_glide(root, folder)?;
    status["glide"] = json!(glide.id());
    status["state"] = json!("running");
    let _ = fs::write(&path, serde_json::to_vec_pretty(&status)?);
    let handles = [glide.as_raw_handle(), server.child.as_raw_handle()];
    // SAFETY: Both process handles remain live through this blocking wait.
    let exited = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
    if exited != WAIT_OBJECT_0 && exited != WAIT_OBJECT_0 + 1 {
        return Err(io::Error::last_os_error());
    }
    drop(server);
    if exited != WAIT_OBJECT_0 {
        status["state"] = json!("server exited early");
        let _ = fs::write(path, serde_json::to_vec_pretty(&status)?);
        return Err(io::Error::other(
            "The local AI server stopped. Quit Glide from the tray and launch it again to restore AI answers.",
        ));
    }
    status["state"] = json!("stopped");
    fs::write(path, serde_json::to_vec_pretty(&status)?)
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let arg = match args.as_slice() {
        [] => "",
        [arg] => arg.to_str().unwrap_or("?"),
        _ => "?",
    };
    let result = env::current_exe().and_then(|exe| {
        let root = exe
            .parent()
            .filter(|p| p.parent().is_some())
            .ok_or_else(|| io::Error::other("Invalid install folder"))?;
        run(root, arg)
    });
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    if arg == "--check" {
        eprintln!("{error}");
    } else {
        let message: Vec<_> = error.to_string().encode_utf16().chain([0]).collect();
        // SAFETY: The title and error strings are NUL-terminated and valid throughout this call.
        unsafe {
            MessageBoxW(
                null_mut(),
                message.as_ptr(),
                w!("Glide Local AI"),
                MB_ICONERROR,
            );
        }
    }
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn respects_profile_changes() {
        let profile = r#"{"Client":"server","LocalModel":"glide-qwen-7b","LocalEndpoint":"http://127.0.0.1:18084/v1/chat/completions","Other":true}"#;
        assert!(matches_provider(profile.as_bytes()).unwrap());
        assert!(matches_provider(format!("\u{feff}{profile}").as_bytes()).unwrap());
        for (key, value) in [("server", "other"), ("18084", "8000"), ("7b", "3b")] {
            assert!(!matches_provider(profile.replace(key, value).as_bytes()).unwrap());
        }
        assert!(!matches_provider(b"{}").unwrap());
    }
    #[test]
    fn rejects_stale_preferences() -> io::Result<()> {
        let path = env::temp_dir().join(format!("glide-settings-{}.json", process::id()));
        let mut settings = Config::default();
        save(&path, None, &settings)?;
        let before = fs::read(&path)?;
        settings.mode = "cpu".into();
        save(&path, Some(&before), &settings)?;
        assert!(save(&path, Some(&before), &Config::default()).is_err());
        assert_eq!(config(Some(&fs::read(&path)?))?.mode, "cpu");
        fs::remove_file(path)
    }
    #[test]
    fn validates_hardware_preferences() {
        assert_eq!(config(None).unwrap().reserve_mib, 1024);
        assert_eq!(config(Some(br#"{"mode":"cpu"}"#)).unwrap().mode, "cpu");
        for bad in [
            r#"{"mode":"gpu"}"#,
            r#"{"reserve_mib":65537}"#,
            r#"{"threads":0}"#,
            r#"{"threads":257}"#,
            r#"{"unknown":1}"#,
        ] {
            assert!(config(Some(bad.as_bytes())).is_err());
        }
    }
}
