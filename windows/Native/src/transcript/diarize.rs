//! One offline Sortformer run per call. Speaker numbers never leave this recording.
use super::{Turn, check};
use crate::{downloads, executor};
use std::{
    io::{BufRead, BufReader, Read},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{ChildExt, CommandExt},
    },
    path::Path,
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    },
    Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread},
};

const MODEL: &str = "diar_streaming_sortformer_4spk-v2.q8_0.gguf";

fn limit(duration: u64) -> Result<OwnedHandle, ()> {
    // SAFETY: Null arguments request an unnamed, non-inheritable job.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(());
    }
    // SAFETY: The successful creation returns sole ownership of the handle.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    limits.ProcessMemoryLimit = (4usize << 30).max((1usize << 30) + 8 * 32 * duration as usize);
    // SAFETY: The job, structure and byte count match the information class.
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

pub(super) fn analyze(path: &Path, duration: u64, cancel: &AtomicBool) -> Result<Vec<Turn>, ()> {
    check(cancel)?;
    let pack = downloads::speaker_directory().map_err(|_| ())?;
    let _pins = downloads::verified_speaker_pack(&pack, cancel).map_err(|_| ())?;
    let system = executor::system_directory().map_err(|_| ())?;
    let job = limit(duration)?;
    let deadline = Instant::now() + Duration::from_millis(60_000 + duration / 2);
    check(cancel)?;
    let mut child = Command::new(pack.join("nemo-speech.exe"))
        .current_dir(&pack)
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .env_clear()
        .env("SystemRoot", system.parent().ok_or(())?)
        .env("PATH", &system)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .arg("diarize")
        .arg(path)
        .arg("--model")
        .arg(pack.join(MODEL))
        .args([
            "--device",
            "cpu",
            "--preset",
            "offline",
            "--onset",
            "0.45",
            "--offset",
            "0.35",
            "--format",
            "rttm",
            "--recording-id",
            "call",
        ])
        .spawn()
        .map_err(|_| ())?;
    // SAFETY: Both handles are live and the primary thread is still suspended.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
        let _ = child.kill();
        return Err(());
    }
    let stdout = child.stdout.take().ok_or(())?;
    // On any early return the job drops before joining the reader, breaking
    // a pending read even if the worker stalled or left a child process.
    thread::scope(move |scope| {
        let reader = thread::Builder::new()
            .spawn_scoped(scope, move || parse(stdout, duration))
            .map_err(|_| ())?;
        // SAFETY: Only this process owns the still-suspended main thread.
        if unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } != 1 {
            return Err(());
        }
        loop {
            check(cancel)?;
            if Instant::now() >= deadline {
                return Err(());
            }
            if let Some(status) = child.try_wait().map_err(|_| ())? {
                if !status.success() {
                    return Err(());
                }
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        drop(job);
        reader.join().map_err(|_| ())?
    })
}

fn seconds(field: &str) -> Result<f64, ()> {
    if !field.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err(());
    }
    field.parse().map_err(|_| ())
}

fn parse(input: impl Read, duration: u64) -> Result<Vec<Turn>, ()> {
    let mut turns = Vec::new();
    let mut reader = BufReader::new(input);
    let mut line = String::new();
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(163)
            .read_line(&mut line)
            .map_err(|_| ())?
            == 0
        {
            break;
        }
        if line.trim_end_matches(['\r', '\n']).len() > 160 || turns.len() >= 150_000 {
            return Err(());
        }
        let words: Vec<_> = line.split_ascii_whitespace().collect();
        let [
            "SPEAKER",
            "call",
            "1",
            from,
            length,
            "<NA>",
            "<NA>",
            label,
            "<NA>",
            "<NA>",
        ] = words.as_slice()
        else {
            return Err(());
        };
        let id = match *label {
            "speaker_1" => 1,
            "speaker_2" => 2,
            "speaker_3" => 3,
            "speaker_4" => 4,
            _ => return Err(()),
        };
        let start = seconds(from)? * 1000.0;
        let end = start + seconds(length)? * 1000.0;
        if !end.is_finite() || start >= duration as f64 || end > duration as f64 + 500.0 {
            return Err(());
        }
        let start = start.round() as u64;
        let end = duration.min(end.round() as u64);
        if end <= start {
            return Err(());
        }
        turns.push(Turn {
            start,
            end,
            number: id,
        });
    }
    turns.sort_by_key(|t| t.start);
    Ok(turns)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_unrelated_or_impossible_speaker_timelines() {
        let sample = "SPEAKER call 1 0.25 1.01 <NA> <NA> speaker_2 <NA> <NA>\r\n";
        assert_eq!(
            parse(sample.as_bytes(), 1200).unwrap(),
            [Turn {
                start: 250,
                end: 1200,
                number: 2
            }]
        );
        for bad in ["SPEAKER clip", "speaker_0", "NaN", "-1", "3.2", "1e2"] {
            let key = if bad.contains(' ') {
                "SPEAKER call"
            } else if bad.contains('_') {
                "speaker_2"
            } else {
                "1.01"
            };
            assert!(parse(sample.replace(key, bad).as_bytes(), 1200).is_err());
        }
    }
}
