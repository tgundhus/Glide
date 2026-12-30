//! Client for the isolated desktop executor. Only compiled Glide actions belong here.
//! The executor validates every target and owns the one-use preview and draft receipts.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, Write};
use std::os::windows::{
    ffi::OsStringExt,
    fs::{MetadataExt, OpenOptionsExt},
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
        FILE_SHARE_READ,
    },
    System::{
        SystemInformation::{GetSystemDirectoryW, GetTickCount64},
        Threading::CREATE_NO_WINDOW,
    },
    UI::WindowsAndMessaging::AllowSetForegroundWindow,
};

const FRAME_LIMIT: usize = 8192;
pub(crate) const MATTERMOST_RESTART: &str = "Mattermost changed. Restart it before trying again.";
const SESSION_LOST: &str = "The action engine stopped. Check the app before trying again.";
const MISMATCH: &str = "The local helper does not match this Glide build. Reinstall Glide.";
const TIMED_OUT: &str = "This action timed out. Check the app before trying again.";

pub(crate) fn system_directory() -> Result<PathBuf, String> {
    let mut buffer = [0u16; 32768];
    // SAFETY: The buffer is writable and its capacity is supplied in UTF-16 units.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err("Windows system folder unavailable.".into());
    }
    Ok(OsString::from_wide(&buffer[..len]).into())
}

/// Keep the file open, denying writes and deletion until the consumer loads it.
pub(crate) fn verified_file(
    path: &Path,
    expected_sha256: &str,
    size: Option<u64>,
) -> Result<File, String> {
    if !path.is_absolute() || expected_sha256.len() != 64 {
        return Err(MISMATCH.into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
        .map_err(|_| MISMATCH)?;
    let meta = file.metadata().map_err(|_| MISMATCH)?;
    if !meta.is_file()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || size.is_some_and(|bytes| bytes != meta.len())
    {
        return Err(MISMATCH.into());
    }
    let mut hasher = Sha256::new();
    io::copy(
        &mut BufReader::with_capacity(128 * 1024, &mut file),
        &mut hasher,
    )
    .map_err(|_| MISMATCH)?;
    if !format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(expected_sha256) {
        return Err(MISMATCH.into());
    }
    file.rewind().map_err(|_| MISMATCH)?;
    Ok(file)
}

/// Pin the exact executable from the host build through CreateProcess. Only the
/// desktop worker needs the Windows profile for resolving installed applications.
pub(crate) fn spawn_verified(
    path: &Path,
    expected_sha256: &str,
    args: &[&OsStr],
) -> Result<Child, String> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(MISMATCH.into());
    }
    let file = verified_file(path, expected_sha256, None)?;
    let system = system_directory()?;
    let windows = system.parent().ok_or("Windows folder unavailable.")?;
    let mut command = Command::new(path);
    command
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(&system)
        .env_clear()
        .env("PATH", &system)
        .env("SystemRoot", windows)
        .env("WINDIR", windows)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if path
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("glide-executor.exe"))
    {
        for name in [
            "ProgramData",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "CommonProgramFiles",
            "CommonProgramFiles(x86)",
            "CommonProgramW6432",
            "USERPROFILE",
            "USERNAME",
            "USERDOMAIN",
            "HOMEDRIVE",
            "HOMEPATH",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
            "PUBLIC",
            "SystemDrive",
            "OS",
            "PROCESSOR_ARCHITECTURE",
            "NUMBER_OF_PROCESSORS",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
    }
    let child = command
        .spawn()
        .map_err(|_| "Could not start the local helper.")?;
    drop(file);
    Ok(child)
}

fn ticks() -> u64 {
    // SAFETY: The helper uses the same argument-free system uptime clock.
    unsafe { GetTickCount64() }
}

struct Frame {
    bytes: Vec<u8>,
    seq: u64,
    identity: bool,
    switch: bool,
}

impl Frame {
    fn encode(action: Value, seq: u64, expires: u64) -> Result<Self, String> {
        let object = action
            .as_object()
            .filter(|v| v.len() == 1)
            .ok_or("Invalid action.")?;
        let (name, _) = object
            .iter()
            .next()
            .filter(|(_, v)| v.is_object())
            .ok_or("Invalid action.")?;
        let identity = name == "mattermost_prepare";
        let switch = matches!(
            name.as_str(),
            "activate" | "builtin" | "website" | "installed" | "favorite"
        );
        let mut request = json!({ "seq": seq, "expires": expires });
        request["action"] = action;
        let mut bytes = vec![0; FRAME_LIMIT + 4];
        let mut body = &mut bytes[4..];
        serde_json::to_writer(&mut body, &request).map_err(|_| "That action is too long.")?;
        let len = FRAME_LIMIT - body.len();
        bytes[..4].copy_from_slice(&(len as u32).to_le_bytes());
        bytes.truncate(len + 4);
        Ok(Self {
            bytes,
            seq,
            identity,
            switch,
        })
    }
}

struct Receipt {
    status: u8,
    identity: Option<String>,
}

fn read_reply(output: &mut impl Read, seq: u64, identity: bool) -> io::Result<Receipt> {
    let mut id = [0; 8];
    let mut status = [0];
    output.read_exact(&mut id)?;
    output.read_exact(&mut status)?;
    if u64::from_le_bytes(id) != seq || status[0] > 15 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut reply = Receipt {
        status: status[0],
        identity: None,
    };
    if identity && reply.status == 0 {
        let mut len = [0; 2];
        output.read_exact(&mut len)?;
        let count = usize::from(u16::from_le_bytes(len));
        let mut bytes = [0; 400];
        if count == 0 || count > bytes.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        output.read_exact(&mut bytes[..count])?;
        let value = std::str::from_utf8(&bytes[..count]).map_err(|_| io::ErrorKind::InvalidData)?;
        let (workspace, handle) = value.split_once("\n@").ok_or(io::ErrorKind::InvalidData)?;
        if workspace.is_empty()
            || workspace.len() > 325
            || handle.is_empty()
            || !workspace
                .bytes()
                .chain(handle.bytes())
                .all(|c| c.is_ascii_graphic())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        reply.identity = Some(value.to_owned());
    }
    Ok(reply)
}

fn failure(code: u8) -> &'static str {
    match code {
        1 => "Glide doesn’t allow this action.",
        2 => "The app or control changed. Select it again or refresh the app list.",
        3 => "Release the keyboard shortcut and try again.",
        5 => "This request expired. Ask again for a fresh preview.",
        6 => "I couldn’t verify that recipient.",
        7 | 12 => "There’s already a draft in this chat. I left it untouched.",
        8 | 13 => "Check the chat. I couldn’t verify the result and won’t repeat the action.",
        9 => "More than one person matches.",
        10 => "There’s already text there. I left it untouched.",
        11 => "I couldn’t verify the text. Check it before trying again.",
        14 => "Windows didn’t let Glide switch windows. Bring the app to the front and try again.",
        15 => MATTERMOST_RESTART,
        _ => "Windows couldn’t complete this action.",
    }
}

pub struct Executor {
    child: Child,
    requests: Option<SyncSender<Frame>>,
    replies: Receiver<Receipt>,
    seq: u64,
}

impl Executor {
    // Only a new user request can create a replacement. A workflow keeps its
    // original session for every step, even if it loses a reply after a write.
    pub fn for_request<'a>(
        slot: &'a mut Option<Self>,
        dir: &Path,
        hash: &str,
    ) -> Result<&'a mut Self, String> {
        if !slot.as_mut().is_some_and(Self::live) {
            slot.take();
            *slot = Some(Self::open(&dir.join("glide-executor.exe"), hash)?);
        }
        slot.as_mut().ok_or_else(|| SESSION_LOST.into())
    }

    fn live(&mut self) -> bool {
        self.requests.is_some() && matches!(self.child.try_wait(), Ok(None))
    }

    pub fn continuation(slot: &mut Option<Self>) -> Option<&mut Self> {
        let worker = slot.as_mut()?;
        worker.live().then_some(worker)
    }

    pub fn open(path: &Path, expected_sha256: &str) -> Result<Self, String> {
        let mut child = spawn_verified(path, expected_sha256, &[])?;
        let (tx, rx) = mpsc::sync_channel::<Frame>(1);
        let (responses, replies) = mpsc::sync_channel(1);
        let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
            terminate(&mut child);
            return Err(SESSION_LOST.into());
        };

        // Run all blocking pipe operations on one disposable thread. Only this
        // session owns its child handles. Broken frames never get retried.
        let started = thread::Builder::new()
            .name("glide-executor-io".into())
            .spawn(move || {
                while let Ok(frame) = rx.recv() {
                    if input
                        .write_all(&frame.bytes)
                        .and_then(|_| input.flush())
                        .is_err()
                    {
                        break;
                    }
                    let Ok(reply) = read_reply(&mut output, frame.seq, frame.identity) else {
                        break;
                    };
                    if responses.send(reply).is_err() {
                        break;
                    }
                }
            });
        if started.is_err() {
            terminate(&mut child);
            return Err(SESSION_LOST.into());
        }
        Ok(Self {
            child,
            requests: Some(tx),
            replies,
            seq: 0,
        })
    }

    /// One action per exchange. Successful replies contain "seq", and a
    /// Mattermost prepare reply also contains the verified "identity" string.
    pub fn execute(&mut self, action: Value, cancel: &AtomicBool) -> Result<Value, String> {
        let deadline = ticks() + 5000;
        let reply = match self.exchange(action, cancel, deadline) {
            Ok(reply) => reply,
            Err(message) => {
                self.close();
                return Err(message);
            }
        };
        if reply.status != 0 {
            return Err(failure(reply.status).into());
        }
        let mut result = json!({ "seq": self.seq });
        if let Some(identity) = reply.identity {
            result["identity"] = Value::String(identity);
        }
        Ok(result)
    }

    fn exchange(
        &mut self,
        action: Value,
        cancel: &AtomicBool,
        deadline: u64,
    ) -> Result<Receipt, String> {
        self.seq = self.seq.checked_add(1).ok_or(SESSION_LOST)?;
        let frame = Frame::encode(action, self.seq, deadline)?;
        if self.child.try_wait().map_err(|_| SESSION_LOST)?.is_some() {
            return Err(SESSION_LOST.into());
        }
        check(cancel, deadline)?;
        if frame.switch {
            // SAFETY: Give permission only to our live, verified helper. Windows
            // may decline. The helper revalidates activation and reports failure.
            unsafe { AllowSetForegroundWindow(self.child.id()) };
        }
        self.requests
            .as_ref()
            .ok_or(SESSION_LOST)?
            .try_send(frame)
            .map_err(|_| SESSION_LOST)?;
        loop {
            check(cancel, deadline)?;
            match self.replies.recv_timeout(Duration::from_millis(8)) {
                Ok(reply) => {
                    check(cancel, deadline)?;
                    return Ok(reply);
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(SESSION_LOST.into()),
            }
        }
    }

    fn close(&mut self) {
        if self.requests.take().is_some() {
            terminate(&mut self.child);
        }
    }
}

fn check(cancel: &AtomicBool, deadline: u64) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled.".into());
    }
    if ticks() >= deadline {
        return Err(TIMED_OUT.into());
    }
    Ok(())
}

fn terminate(child: &mut Child) {
    if child.kill().is_ok() {
        let _ = child.wait();
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_little_endian_bounded_and_single_action() {
        let action = json!({"builtin":{"name":"calculator"}});
        let frame = Frame::encode(action.clone(), 42, 233).unwrap();
        assert!(frame.switch && !frame.identity);
        let length = u32::from_le_bytes(frame.bytes[..4].try_into().unwrap()) as usize;
        assert_eq!(length, frame.bytes.len() - 4);
        let decoded: Value = serde_json::from_slice(&frame.bytes[4..]).unwrap();
        assert_eq!(decoded, json!({"seq":42,"expires":233,"action":action}));
        for bad in [
            json!(null),
            json!({}),
            json!({"ping":false}),
            json!({"ping":{},"builtin":{}}),
            json!({"notepad":{"text":"ø".repeat(FRAME_LIMIT/2)}}),
        ] {
            assert!(Frame::encode(bad, 1, 23).is_err());
        }
    }

    #[test]
    fn replies_are_bound_to_the_pending_operation() {
        let mut wire = 4u64.to_le_bytes().to_vec();
        wire.push(0);
        assert!(read_reply(&mut wire.as_slice(), 3, false).is_err());
        assert!(read_reply(&mut wire.as_slice(), 4, true).is_err());
        wire[8] = 16;
        assert!(read_reply(&mut wire.as_slice(), 4, false).is_err());
        wire[8] = 15;
        let restart = read_reply(&mut wire.as_slice(), 4, true).unwrap();
        assert!(restart.identity.is_none());
        assert_eq!(
            failure(restart.status),
            "Mattermost changed. Restart it before trying again."
        );
        wire[8] = 6;
        assert_eq!(read_reply(&mut wire.as_slice(), 4, true).unwrap().status, 6);
        wire[8] = 0;
        for invalid in ["", "abc", "space\n@", "space\n@a\nb", &"a".repeat(401)] {
            let mut reply = wire.clone();
            reply.extend((invalid.len() as u16).to_le_bytes());
            reply.extend(invalid.as_bytes());
            assert!(read_reply(&mut reply.as_slice(), 4, true).is_err());
        }
        let identity = "example.org/test\n@alex";
        wire.extend((identity.len() as u16).to_le_bytes());
        wire.extend(identity.as_bytes());
        let reply = read_reply(&mut wire.as_slice(), 4, true).unwrap();
        assert_eq!(reply.identity.as_deref(), Some(identity));
    }

    #[test]
    fn verifies_exact_file_size_digest_and_deadline() {
        let path = std::env::current_exe().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let digest = format!("{:X}", Sha256::digest(&bytes));
        assert!(verified_file(&path, &digest, Some(1)).is_err());
        assert!(verified_file(&path, &"0".repeat(64), None).is_err());
        assert!(verified_file(Path::new("helper.exe"), &digest, None).is_err());
        let mut file = verified_file(&path, &digest, Some(bytes.len() as u64)).unwrap();
        assert_eq!(file.stream_position().unwrap(), 0);
        assert!(check(&AtomicBool::new(true), ticks() + 5000).is_err());
        assert!(check(&AtomicBool::new(false), ticks()).is_err());
    }

    #[test]
    #[ignore = "requires GLIDE_TEST_EXECUTOR and GLIDE_TEST_EXECUTOR_SHA256"]
    fn live_executor_ping_and_cancel() {
        let exe = PathBuf::from(std::env::var_os("GLIDE_TEST_EXECUTOR").unwrap());
        let hash = std::env::var("GLIDE_TEST_EXECUTOR_SHA256").unwrap();
        assert!(Executor::open(&exe, &"0".repeat(64)).is_err());
        let mut worker = Executor::open(&exe, &hash).unwrap();
        let cancel = AtomicBool::new(false);
        let ping = json!({"ping":{}});
        assert_eq!(
            worker.execute(ping.clone(), &cancel).unwrap(),
            json!({"seq":1})
        );
        assert_eq!(
            worker.execute(ping.clone(), &cancel).unwrap(),
            json!({"seq":2})
        );
        cancel.store(true, Ordering::Release);
        assert!(worker.execute(ping.clone(), &cancel).is_err());
        cancel.store(false, Ordering::Release);
        assert!(worker.execute(ping, &cancel).is_err());
        assert!(worker.child.try_wait().unwrap().is_some());
        let mut slot = Some(worker);
        assert!(Executor::continuation(&mut slot).is_none());
        let dir = exe.parent().unwrap();
        assert!(Executor::for_request(&mut slot, dir, &"0".repeat(64)).is_err());
        assert!(slot.is_none());
        let recovered = Executor::for_request(&mut slot, dir, &hash).unwrap();
        assert_eq!(
            recovered.execute(json!({"ping":{}}), &cancel).unwrap()["seq"],
            1
        );
        let next = Executor::for_request(&mut slot, dir, &hash).unwrap();
        assert_eq!(next.execute(json!({"ping":{}}), &cancel).unwrap()["seq"], 2);
        terminate(&mut next.child);
        assert!(Executor::continuation(&mut slot).is_none());
        let fresh = Executor::for_request(&mut slot, dir, &hash).unwrap();
        assert_eq!(
            fresh.execute(json!({"ping":{}}), &cancel).unwrap()["seq"],
            1
        );
    }
}
