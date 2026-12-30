//! Local-only meeting transcript. A numbered transcript is always the original.
//! Optional roster evidence and confirmed display names never enter a provider.
mod audio;
mod diarize;
mod memory;
mod names;
mod review;
mod roster;

use crate::{downloads, synth::voices, voice::MeetingDecoder};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};

pub use names::{Evidence, Review, watch};
pub use review::review;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeakerStatus {
    Off,
    Unavailable,
    NoTurns,
    Unassigned,
    Numbered,
}

pub struct Report {
    pub speakers: SpeakerStatus,
    pub review: Option<Review>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Turn {
    start: u64,
    end: u64,
    number: u8,
}

pub fn installed() -> bool {
    downloads::speakers_installed()
}
pub fn ready(dir: &Path) -> bool {
    MeetingDecoder::available(dir)
}

pub fn clear_names() -> Result<(), String> {
    memory::clear().map_err(|()| "Could not clear the saved speaker names.".into())
}

// A failed analysis must not discard usable audio or pass for a silent call.
fn speaker_turns(
    enabled: bool,
    analyze: impl FnOnce() -> Result<Vec<Turn>, ()>,
) -> (Vec<Turn>, SpeakerStatus) {
    if !enabled {
        return (Vec::new(), SpeakerStatus::Off);
    }
    match analyze() {
        Err(()) => (Vec::new(), SpeakerStatus::Unavailable),
        Ok(turns) if turns.is_empty() => (turns, SpeakerStatus::NoTurns),
        Ok(turns) => (turns, SpeakerStatus::Unassigned),
    }
}

pub fn write(
    dir: &Path,
    folder: &Path,
    app: &str,
    speakers: bool,
    evidence: Option<Evidence>,
    cancel: &AtomicBool,
    progress: impl FnMut(u8),
) -> Result<Report, String> {
    let run = || -> Result<Report, ()> {
        check(cancel)?;
        let _folder = voices::pin_directory(folder)?;
        let mic = audio::Track::open(folder, "mic.wav")?;
        let call = audio::Track::open(folder, "call.wav")?;
        let (turns, status) = speaker_turns(speakers && call.duration() > 0, || {
            diarize::analyze(&folder.join("call.wav"), call.duration(), cancel)
        });
        check(cancel)?;
        let used = audio::decode(dir, folder, mic, call, &turns, cancel, progress)?;
        if used.is_empty() {
            return Ok(Report {
                speakers: status,
                review: None,
            });
        }
        Ok(Report {
            speakers: SpeakerStatus::Numbered,
            review: evidence.and_then(|e| e.resolve(folder, app, &turns, &used, cancel)),
        })
    };
    run().map_err(|()| {
        if cancel.load(Ordering::Acquire) {
            "Transcription cancelled. Your audio is saved."
        } else {
            "Could not transcribe this meeting. Your audio is saved."
        }
        .into()
    })
}

fn check(cancel: &AtomicBool) -> Result<(), ()> {
    if cancel.load(Ordering::Acquire) {
        Err(())
    } else {
        Ok(())
    }
}

// The caller holds leases on every ancestor. Keep a partial transcript out
// of sight and never overwrite either copy. Only the encrypted cache replaces.
fn publish(
    folder: &Path,
    name: &str,
    replace: bool,
    cancel: &AtomicBool,
    body: impl FnOnce(&mut BufWriter<File>) -> Result<(), ()>,
) -> Result<(), ()> {
    check(cancel)?;
    let stage = folder.join(format!(
        "{:?}.part",
        windows::core::GUID::new().map_err(|_| ())?
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&stage)
        .map_err(|_| ())?;
    let result = (|| {
        let mut output = BufWriter::new(file);
        body(&mut output)?;
        output.flush().map_err(|_| ())?;
        drop(output);
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let from = wide(&stage);
        let to = wide(&folder.join(name));
        let flags = if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
        check(cancel)?;
        // SAFETY: Both null-terminated absolute paths live through the same-directory move.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } == 0 {
            return Err(());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analysis_failure_is_distinct_from_no_turns_and_disabled_analysis() {
        assert_eq!(
            speaker_turns(false, || panic!("disabled analysis")),
            (vec![], SpeakerStatus::Off)
        );
        assert_eq!(
            speaker_turns(true, || Err(())),
            (vec![], SpeakerStatus::Unavailable)
        );
        assert_eq!(
            speaker_turns(true, || Ok(vec![])),
            (vec![], SpeakerStatus::NoTurns)
        );
        let turn = Turn {
            number: 1,
            start: 500,
            end: 1500,
        };
        assert_eq!(
            speaker_turns(true, || Ok(vec![turn])),
            (vec![turn], SpeakerStatus::Unassigned)
        );
    }

    #[test]
    fn local_silence_skips_models_and_never_replaces_or_publishes_partial_text() {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join(r".tmp\native-transcript-tests");
        fs::create_dir_all(&parent).unwrap();
        let dir = parent.join(format!(
            "{:032x}",
            windows::core::GUID::new().unwrap().to_u128()
        ));
        fs::create_dir(&dir).unwrap();
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&32_036u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.extend_from_slice(b"\x02\0\x10\0data");
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.resize(32_044, 0);
        for name in ["mic.wav", "call.wav"] {
            fs::write(dir.join(name), &wav).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let transcript = dir.join("transcript.txt");
        let decode = |stop: bool| {
            write(&dir, &dir, "Teams", false, None, &cancel, |progress| {
                if stop && progress > 0 {
                    cancel.store(true, Ordering::Release);
                }
            })
        };
        assert!(decode(true).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        cancel.store(false, Ordering::Release);
        let result = decode(false).unwrap();
        assert_eq!(result.speakers, SpeakerStatus::Off);
        assert!(result.review.is_none());
        assert_eq!(
            fs::read_to_string(&transcript).unwrap().trim(),
            "No speech detected."
        );
        fs::write(&transcript, "Original").unwrap();
        assert!(decode(false).is_err());
        assert_eq!(fs::read_to_string(&transcript).unwrap(), "Original");
        for name in ["mic.wav", "call.wav", "transcript.txt"] {
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
}
