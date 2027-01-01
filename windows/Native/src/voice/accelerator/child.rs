//! The GPU decoder owns its DLLs and model in a separate process. Only this
//! supervisor owns the process handle, so a blocked pipe cannot prevent Stop.
use crate::executor;
use std::{
    fs::File,
    io::{Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{ChildExt, CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread, WaitForSingleObject},
    },
};

const MAX_REQUEST: usize = 1_100_000;
const MAX_REPLY: usize = 32_768;
const POLL: Duration = Duration::from_millis(8);

fn new_job() -> Result<OwnedHandle, ()> {
    // SAFETY: A new unnamed job with a non-inheritable handle.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(());
    }
    // SAFETY: CreateJobObjectW transferred sole ownership of the handle.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The job is live and the buffer matches the information class.
    if unsafe {
        SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(());
    }
    Ok(job)
}

fn transfer(writer: &mut impl Write, reader: &mut impl Read, frame: &[u8]) -> Option<Vec<u8>> {
    if !(1..=MAX_REQUEST).contains(&frame.len()) {
        return None;
    }
    writer.write_all(&(frame.len() as u32).to_le_bytes()).ok()?;
    writer.write_all(frame).ok()?;
    writer.flush().ok()?;
    let mut header = [0; 4];
    reader.read_exact(&mut header).ok()?;
    let size = u32::from_le_bytes(header) as usize;
    if !(1..=MAX_REPLY).contains(&size) {
        return None;
    }
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

pub(in crate::voice) struct Worker {
    child: Child,
    _image: File,
    job: Option<OwnedHandle>,
    requests: Option<SyncSender<Vec<u8>>>,
    replies: Receiver<Vec<u8>>,
    pipe: Option<JoinHandle<()>>,
}

impl Worker {
    pub(super) fn start() -> Result<Self, ()> {
        Self::launch(&std::env::current_exe().map_err(|_| ())?)
    }

    #[cfg(test)]
    pub(super) fn test_start(exe: &Path) -> Result<Self, ()> {
        Self::launch(exe)
    }

    fn launch(exe: &Path) -> Result<Self, ()> {
        if !exe.is_absolute()
            || !exe
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
        {
            return Err(());
        }
        let image = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(exe)
            .map_err(|_| ())?;
        let metadata = image.metadata().map_err(|_| ())?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(());
        }
        let system = executor::system_directory().map_err(|_| ())?;
        let windows = system.parent().ok_or(())?;
        let mut cmd = Command::new(exe);
        cmd.arg("--speech-engine")
            .current_dir(&system)
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .env_clear()
            .env("SystemRoot", windows)
            .env("WINDIR", windows)
            .env("PATH", &system)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for key in ["USERPROFILE", "LOCALAPPDATA", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        let job = new_job()?;
        let (requests, input) = mpsc::sync_channel::<Vec<u8>>(1);
        let (output, replies) = mpsc::sync_channel(1);
        let mut worker = Self {
            child: cmd.spawn().map_err(|_| ())?,
            _image: image,
            job: None,
            requests: Some(requests),
            replies,
            pipe: None,
        };
        // SAFETY: Both handles are live. No decoder code runs before assignment.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), worker.child.as_raw_handle()) }
            == 0
        {
            return Err(());
        }
        worker.job = Some(job);
        let mut writer = worker.child.stdin.take().ok_or(())?;
        let mut reader = worker.child.stdout.take().ok_or(())?;
        worker.pipe = Some(
            thread::Builder::new()
                .name("Glide speech pipe".into())
                .spawn(move || {
                    while let Ok(frame) = input.recv() {
                        let Some(bytes) = transfer(&mut writer, &mut reader, &frame) else {
                            break;
                        };
                        if output.try_send(bytes).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|_| ())?,
        );
        // SAFETY: This child owns the only still-suspended primary thread.
        if unsafe { ResumeThread(worker.child.main_thread_handle().as_raw_handle()) } != 1 {
            return Err(());
        }
        Ok(worker)
    }

    pub(super) fn exchange(
        &mut self,
        frame: Vec<u8>,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<Vec<u8>, ()> {
        let start = Instant::now();
        let ready = || !cancel.load(Ordering::Acquire) && start.elapsed() < timeout;
        if ready()
            && (1..=MAX_REQUEST).contains(&frame.len())
            && let Some(tx) = &self.requests
            && tx.try_send(frame).is_ok()
        {
            while ready() {
                let left = timeout.saturating_sub(start.elapsed());
                match self.replies.recv_timeout(left.min(POLL)) {
                    Ok(bytes) if ready() => return Ok(bytes),
                    Err(RecvTimeoutError::Timeout) => continue,
                    _ => break,
                }
            }
        }
        // Never allow a late or partial response to satisfy another command.
        self.stop();
        Err(())
    }

    fn stop(&mut self) {
        if self.requests.take().is_none() {
            return;
        }
        super::READY.store(false, Ordering::Release);
        // Closing the job interrupts both directions of pipe I/O and covers
        // children of the decoder. A failed assignment left it suspended.
        if self.job.take().is_none() {
            let _ = self.child.kill();
        }
        // Bound cleanup even if termination is delayed inside a GPU driver.
        if finished(&self.child) {
            let _ = self.child.wait();
        }
        if let Some(pipe) = self.pipe.take()
            && finished(&pipe)
        {
            let _ = pipe.join();
        }
    }
}

fn finished(handle: &impl AsRawHandle) -> bool {
    // SAFETY: The borrowed process or thread owns the handle throughout the wait.
    unsafe { WaitForSingleObject(handle.as_raw_handle(), 100) == WAIT_OBJECT_0 }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_consumes_only_its_own_reply() {
        let mut writes = Vec::new();
        let mut reads: &[u8] = &[1, 0, 0, 0, 7, 1, 0, 0, 0, 8];
        for expected in [7, 8] {
            assert_eq!(
                transfer(&mut writes, &mut reads, &[9]),
                Some(vec![expected])
            );
        }
        assert_eq!(writes, [1, 0, 0, 0, 9, 1, 0, 0, 0, 9]);
        assert!(reads.is_empty());
    }

    #[test]
    fn bad_sizes_and_truncated_replies_fail_closed() {
        let mut writes = Vec::new();
        for bad in [vec![], vec![0; MAX_REQUEST + 1]] {
            assert!(transfer(&mut writes, &mut &[1u8][..], &bad).is_none());
        }
        assert!(writes.is_empty());
        for mut bad in [
            &[1, 0][..],
            &[0, 0, 0, 0],
            &[1, 128, 0, 0],
            &[2, 0, 0, 0, 1],
        ] {
            assert!(transfer(&mut writes, &mut bad, &[1]).is_none());
        }
    }
}
