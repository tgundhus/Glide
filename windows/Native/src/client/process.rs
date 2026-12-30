//! Only the caller's pinned executable and validated flags enter the command line.
//! Keep both vendor output streams private, including on failure.

use super::trust::pin_folder;
use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::{
    ffi::OsStringExt,
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::{ChildExt, CommandExt},
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Instant;
use windows::core::GUID;
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ,
    },
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        SystemInformation::GetSystemDirectoryW,
        Threading::{
            CREATE_NEW_CONSOLE, CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread,
            WaitForSingleObject,
        },
    },
};

const FAILED: &str = "Couldn’t run the client. Check its installation and sign-in in Settings.";
const STALE: &str = "The window changed. Ask again with the app in front.";
const LIMIT: usize = 131_072;
const MAX_IMAGE: usize = 2 * 1024 * 1024;

struct Folder {
    path: PathBuf,
    _parents: Vec<File>,
}

impl Folder {
    fn fresh() -> Option<Self> {
        let mut path = PathBuf::from(env::var_os("LOCALAPPDATA")?);
        let mut parents = pin_folder(&path)?;
        for name in ["Clicky", "clients"] {
            path.push(name);
            if let Err(error) = fs::create_dir(&path)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return None;
            }
            parents = pin_folder(&path)?;
        }
        path.push(format!("{:032x}", GUID::new().ok()?.to_u128()));
        fs::create_dir(&path).ok()?;
        Some(Self {
            path,
            _parents: parents,
        })
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // Never recurse into content a client may have created.
        let _ = fs::remove_dir(&self.path);
    }
}

// Codex accepts attachments by filename. The caller holds the non-reparse folder
// lease, and this non-inheritable handle denies writers and replacement until exit.
fn open_image(folder: &Path, jpeg: &[u8]) -> io::Result<File> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .attributes(FILE_ATTRIBUTE_TEMPORARY)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(folder.join("window.jpg"))?;
    file.write_all(jpeg)?;
    file.flush()?;
    Ok(file)
}

fn valid_image(jpeg: &[u8]) -> bool {
    (4..=MAX_IMAGE).contains(&jpeg.len())
        && jpeg.starts_with(&[0xff, 0xd8, 0xff])
        && jpeg.ends_with(&[0xff, 0xd9])
}

fn command(path: &Path, args: &[String], folder: &Path) -> Option<Command> {
    if !path.is_absolute() || !path.extension()?.eq_ignore_ascii_case("exe") {
        return None;
    }
    let mut buffer = [0u16; 32768];
    // SAFETY: GetSystemDirectoryW receives the actual writable capacity in UTF-16 units.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    let system = PathBuf::from(OsString::from_wide(&buffer[..len]));
    let windows = system.parent()?;
    let mut cmd = Command::new(path);
    cmd.args(args)
        .current_dir(folder)
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .env("SystemRoot", windows)
        .env("WINDIR", windows)
        .env("PATH", env::join_paths([system.as_path(), windows]).ok()?)
        .env("ComSpec", system.join("cmd.exe"))
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
    for name in [
        "TEMP",
        "TMP",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "HOMEDRIVE",
        "HOMEPATH",
        "USERNAME",
        "PROGRAMDATA",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "SystemDrive",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    Some(cmd)
}

fn setup_args(client: super::Client, update: bool) -> &'static [&'static str] {
    match (update, client) {
        (true, _) => &["update"],
        (false, super::Client::Codex) => &["login"],
        (false, super::Client::Claude) => &["auth", "login", "--claudeai"],
    }
}

// Called only by the explicit Sign in or Update button. No model, source,
// environment override or question from settings is accepted as a setup flag.
pub(super) fn setup(
    client: super::Client,
    lease: super::trust::Lease,
    update: bool,
) -> Result<(), String> {
    let folder = Folder::fresh().ok_or(FAILED)?;
    let pinned = pin_folder(&folder.path).ok_or(FAILED)?;
    let args = setup_args(client, update)
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>();
    let mut cmd = command(&lease.path, &args, &folder.path).ok_or(FAILED)?;
    cmd.creation_flags(CREATE_NEW_CONSOLE)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let mut child = cmd.spawn().map_err(|_| FAILED)?;
    // The updater must be able to replace itself once the signed image is running.
    drop(lease);
    let _ = thread::Builder::new()
        .name("glide-client-setup".into())
        .spawn(move || {
            let _ = child.wait();
            if let Ok(mut state) = client.cache().lock() {
                *state = None;
            }
            drop(pinned);
            drop(folder);
        });
    Ok(())
}

fn new_job() -> Option<OwnedHandle> {
    // SAFETY: Null arguments request a new unnamed, non-inheritable job.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: A successful CreateJobObjectW gives us sole ownership.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The job is live and the struct and length match the information class.
    let set = unsafe {
        SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    };
    (set != 0).then_some(job)
}

fn capture(mut stream: impl Read) -> Result<String, &'static str> {
    // At most three UTF-8 bytes per UTF-16 unit. Drain an oversize stream without
    // growing the buffer or leaving the client blocked on a full pipe.
    let mut bytes = Vec::new();
    stream
        .by_ref()
        .take((LIMIT * 3 + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| FAILED)?;
    if bytes.len() > LIMIT * 3 {
        let _ = io::copy(&mut stream, &mut io::sink());
        return Err(FAILED);
    }
    let text = String::from_utf8(bytes).map_err(|_| FAILED)?;
    (text.encode_utf16().count() <= LIMIT)
        .then_some(text)
        .ok_or(FAILED)
}

// Claude's verbose visual stream may include much larger connector payloads
// than the final result. Bound the entire stream and keep only the terminal
// result. Never accumulate connector data or expose the client's working notes.
fn capture_claude(stream: impl Read, lookups: bool) -> Result<String, &'static str> {
    const LINE: usize = 65_536;
    let mut available: usize = if lookups {
        32 * 1024 * 1024
    } else {
        1024 * 1024
    };
    let mut reader = BufReader::new(stream);
    let mut data = Vec::new();
    let mut skipping = false;
    let mut answer = None;
    loop {
        data.clear();
        let count = reader
            .by_ref()
            .take((LINE + 1) as u64)
            .read_until(b'\n', &mut data)
            .map_err(|_| FAILED)?;
        if count == 0 {
            break;
        }
        available = available.checked_sub(count).ok_or(FAILED)?;
        let complete = data.last() == Some(&b'\n');
        if complete {
            data.pop();
        }
        if data.len() > LINE || skipping {
            if !lookups || answer.is_some() {
                return Err(FAILED);
            }
            skipping = !complete;
            continue;
        }
        if data.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if answer.is_some() {
            return Err(FAILED);
        }
        if super::wire::terminal(&data).ok_or(FAILED)? {
            answer = Some(String::from_utf8(std::mem::take(&mut data)).map_err(|_| FAILED)?);
        }
    }
    answer.ok_or(FAILED)
}

pub(super) fn check(cancel: &AtomicBool, deadline: Instant) -> Result<(), &'static str> {
    if cancel.load(Ordering::Acquire) {
        Err("Cancelled.")
    } else if Instant::now() >= deadline {
        Err("The client took too long to respond.")
    } else {
        Ok(())
    }
}

fn wait(child: &mut Child, cancel: &AtomicBool, deadline: Instant) -> Result<(), &'static str> {
    loop {
        check(cancel, deadline)?;
        // SAFETY: The child owns a live process handle throughout this bounded wait.
        match unsafe { WaitForSingleObject(child.as_raw_handle(), 20) } {
            WAIT_TIMEOUT => continue,
            WAIT_OBJECT_0 if child.wait().is_ok_and(|s| s.success()) => return Ok(()),
            _ => return Err(FAILED),
        }
    }
}

pub(super) fn run(
    path: &Path,
    args: &[String],
    input: Option<&str>,
    cancel: &AtomicBool,
    deadline: Instant,
    image: Option<&[u8]>,
    current: impl Fn() -> bool,
) -> Result<(String, String), String> {
    check(cancel, deadline)?;
    if image.is_some_and(|jpeg| input.is_none() || !valid_image(jpeg)) {
        return Err("The window image is invalid. Ask again with the app in front.".into());
    }
    let folder = Folder::fresh().ok_or(FAILED)?;
    let _lease = pin_folder(&folder.path).ok_or(FAILED)?;
    let _attachment = image
        .map(|jpeg| open_image(&folder.path, jpeg))
        .transpose()
        .map_err(|_| FAILED)?;
    let job = new_job().ok_or(FAILED)?;
    let mut cmd = command(path, args, &folder.path).ok_or(FAILED)?;
    if !current() {
        return Err(STALE.into());
    }
    check(cancel, deadline)?;
    let mut child = cmd.spawn().map_err(|_| FAILED)?;
    // SAFETY: The owned job and suspended process handles are valid. Do not resume
    // on failure, even if Windows refuses a nested job.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
        let _ = child.kill();
        return Err(FAILED.into());
    }
    let mut stdin = child.stdin.take().ok_or(FAILED)?;
    let stdout = child.stdout.take().ok_or(FAILED)?;
    let stderr = child.stderr.take().ok_or(FAILED)?;
    let stream = args
        .windows(2)
        .any(|pair| pair == ["--output-format", "stream-json"]);
    let lookups = args.iter().any(|arg| arg == "--allowedTools");
    // Move the job into the closure so it drops before the scope joins, even on
    // cancellation. This releases pipes held by any descendants of the client.
    let result = thread::scope(move |scope| -> Result<_, &'static str> {
        let out = thread::Builder::new()
            .spawn_scoped(scope, move || {
                if stream {
                    capture_claude(stdout, lookups)
                } else {
                    capture(stdout)
                }
            })
            .map_err(|_| FAILED)?;
        let err = thread::Builder::new()
            .spawn_scoped(scope, move || capture(stderr))
            .map_err(|_| FAILED)?;
        if !current() {
            return Err(STALE);
        }
        check(cancel, deadline)?;
        // SAFETY: The primary thread is still owned by child and suspended exactly once.
        if unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } != 1 {
            return Err(FAILED);
        }
        let writer = thread::Builder::new()
            .spawn_scoped(scope, move || {
                check(cancel, deadline)?;
                stdin
                    .write_all(input.unwrap_or_default().as_bytes())
                    .map_err(|_| FAILED)
            })
            .map_err(|_| FAILED)?;
        wait(&mut child, cancel, deadline)?;
        drop(job);
        writer.join().map_err(|_| FAILED)??;
        Ok((
            out.join().map_err(|_| FAILED)??,
            err.join().map_err(|_| FAILED)??,
        ))
    })?;
    check(cancel, deadline)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_stream_retains_only_a_single_terminal_result() {
        let result = r#"{"type":"result","result":"done","subtype":"success","is_error":false}"#;
        let context = format!(
            "{{\"type\":\"user\",\"content\":\"{}\"}}\n{result}\n",
            "x".repeat(240_000)
        );
        assert_eq!(capture_claude(context.as_bytes(), true).unwrap(), result);
        assert!(capture_claude(context.as_bytes(), false).is_err());
        assert!(capture_claude(format!("{result}\n{result}").as_bytes(), true).is_err());
        assert!(
            capture_claude(format!("{{\"type\":\"error\"}}\n{result}").as_bytes(), true).is_err()
        );
    }

    #[test]
    fn interactive_setup_accepts_only_fixed_flags() {
        use super::super::Client;
        assert_eq!(setup_args(Client::Codex, false), ["login"]);
        assert_eq!(
            setup_args(Client::Claude, false),
            ["auth", "login", "--claudeai"]
        );
        for client in [Client::Codex, Client::Claude] {
            assert_eq!(setup_args(client, true), ["update"]);
        }
    }

    #[test]
    fn utf16_limit_and_invalid_output() {
        let text = "å".repeat(LIMIT);
        assert_eq!(capture(text.as_bytes()).unwrap(), text);
        assert_eq!(capture("🙂".repeat(LIMIT / 2 + 1).as_bytes()), Err(FAILED));
        let bytes = vec![b'a'; LIMIT * 4];
        let mut stream = bytes.as_slice();
        assert_eq!(capture(&mut stream), Err(FAILED));
        assert!(stream.is_empty());
        assert_eq!(capture(&[0xff][..]), Err(FAILED));
    }

    #[test]
    fn cancellation_and_deadline_stop_before_launch() {
        let cancel = AtomicBool::new(true);
        assert_eq!(
            run(
                Path::new(""),
                &[],
                None,
                &cancel,
                Instant::now(),
                None,
                || true
            ),
            Err("Cancelled.".into())
        );
        let active = AtomicBool::new(false);
        let expired = Instant::now();
        assert_eq!(
            run(
                Path::new(""),
                &[],
                Some("private prompt"),
                &active,
                expired,
                None,
                || true
            ),
            Err("The client took too long to respond.".into())
        );
    }

    #[test]
    fn rejects_relative_names_and_command_scripts() {
        for name in ["client.exe", r"C:\Apps\client.cmd", r"C:\Apps\client.bat"] {
            assert!(command(Path::new(name), &[], Path::new(".")).is_none());
        }
    }

    #[test]
    fn image_size_and_markers_are_checked_before_file_creation() {
        let mut image = vec![0u8; MAX_IMAGE];
        image[..3].copy_from_slice(&[0xff, 0xd8, 0xff]);
        image[MAX_IMAGE - 2..].copy_from_slice(&[0xff, 0xd9]);
        assert!(valid_image(&image));
        assert!(!valid_image(&image[1..]));
        assert!(!valid_image(&image[..MAX_IMAGE - 1]));
        assert!(!valid_image(&[]));
        image.extend_from_slice(&[0xff, 0xd9]);
        assert!(!valid_image(&image));
    }
}
