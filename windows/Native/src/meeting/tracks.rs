//! Locally pinned output folder and two time-aligned PCM WAV streams.
use crate::{synth::voices, veya};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, SyncSender},
    thread::{self, JoinHandle},
};
use windows::Win32::{
    Storage::FileSystem::GetDiskFreeSpaceExW,
    System::{Com::CoCreateGuid, SystemInformation::GetLocalTime},
};
use windows::core::HSTRING;

pub(super) const RATE: i64 = 16_000;
pub(super) const LIMIT: i64 = RATE * 8 * 3600;
pub(super) static SILENCE: [u8; 32_000] = [0; 32_000];

fn space(path: &Path, minimum_mb: u64) -> Result<(), ()> {
    let mut free = 0;
    // SAFETY: A terminated local path and a writable count of available bytes.
    unsafe {
        GetDiskFreeSpaceExW(
            &HSTRING::from(path.as_os_str()),
            Some(&mut free),
            None,
            None,
        )
        .map_err(|_| ())?;
    }
    (free >= minimum_mb * 1024 * 1024).then_some(()).ok_or(())
}

pub(super) struct Folder {
    pub(super) path: PathBuf,
    _leases: Vec<File>,
}

impl Folder {
    pub(super) fn create() -> Result<Self, ()> {
        let mut path = veya::local_app_data().ok_or(())?;
        let mut leases = voices::pin_directory(&path)?;
        for part in ["Clicky", "Meetings"] {
            path.push(part);
            match fs::create_dir(&path) {
                Ok(()) => (),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
                _ => return Err(()),
            }
            leases.push(voices::lease(&path, true)?.0);
        }
        space(&path, 64)?;
        // SAFETY: Value-returning Windows time and GUID functions.
        let (time, guid) = unsafe { (GetLocalTime(), CoCreateGuid().map_err(|_| ())?) };
        path.push(format!(
            "{:04}-{:02}-{:02} {:02}-{:02}-{:02}-{:08x}",
            time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond, guid.data1
        ));
        fs::create_dir(&path).map_err(|_| ())?;
        leases.push(voices::lease(&path, true)?.0);
        Ok(Self {
            path,
            _leases: leases,
        })
    }
}

struct Track<W> {
    file: W,
    frames: i64,
    checkpoint: i64,
    audio: bool,
}

impl<W: Write + Seek> Track<W> {
    fn new(mut file: W) -> io::Result<Self> {
        file.write_all(b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0")?;
        file.write_all(&(RATE as u32).to_le_bytes())?;
        file.write_all(&((2 * RATE) as u32).to_le_bytes())?;
        file.write_all(b"\x02\0\x10\0data\0\0\0\0")?;
        Ok(Self {
            file,
            frames: 0,
            checkpoint: 0,
            audio: false,
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        let size = (self.frames * 2) as u32;
        self.file.seek(SeekFrom::Start(4))?;
        self.file.write_all(&(size + 36).to_le_bytes())?;
        self.file.seek(SeekFrom::Start(40))?;
        self.file.write_all(&size.to_le_bytes())?;
        self.file.seek(SeekFrom::End(0))?;
        self.file.flush()?;
        self.checkpoint = self.frames;
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let frames = (bytes.len() / 2) as i64;
        if !bytes.len().is_multiple_of(2) || self.frames + frames > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.file.write_all(bytes)?;
        self.frames += frames;
        if self.frames - self.checkpoint >= RATE {
            self.flush()?;
        }
        Ok(())
    }

    fn pad(&mut self, end: i64) -> io::Result<()> {
        if end > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        while self.frames < end {
            self.write(&SILENCE[..((end - self.frames).min(RATE) * 2) as usize])?;
        }
        Ok(())
    }

    fn finish(&mut self, end: i64) -> io::Result<()> {
        let result = self.pad(end).and_then(|_| self.flush());
        if result.is_err() {
            // Only the fixed-size header is safe to retry. A partial write
            // may have advanced the file beyond the last confirmed frame.
            let _ = self.flush();
        }
        result
    }

    fn append(&mut self, mut position: i64, bytes: &[u8]) -> io::Result<()> {
        // The audio thread checks elapsed time between drains. The last
        // packet in a drain may straddle the eight-hour boundary.
        if position >= LIMIT {
            return Ok(());
        }
        if self.frames > 0 && self.frames.abs_diff(position) < (RATE / 200) as u64 {
            position = self.frames;
        }
        self.pad(position)?;
        let overlap = self.frames.abs_diff(position);
        if overlap >= (bytes.len() / 2) as u64 {
            return Ok(());
        }
        let rest = &bytes[overlap as usize * 2..];
        let rest = &rest[..rest.len().min((LIMIT - self.frames) as usize * 2)];
        self.audio |= rest.iter().any(|&b| b != 0);
        self.write(rest)
    }
}

enum Packet {
    Audio(bool, i64, Vec<u8>),
    End(i64),
}

pub(super) struct Saved {
    pub(super) mic: bool,
    pub(super) call: bool,
    pub(super) interrupted: bool,
}

fn write_tracks<W: Write + Seek>(
    mut mic: Track<W>,
    mut call: Track<W>,
    packets: impl IntoIterator<Item = Packet>,
    reserve: impl Fn() -> Result<(), ()>,
) -> Result<Saved, ()> {
    let mut check = 30 * RATE;
    let mut end = None;
    for packet in packets {
        match packet {
            Packet::Audio(local, pos, bytes) => {
                let track = if local { &mut mic } else { &mut call };
                if track.append(pos, &bytes).is_err()
                    || (local && call.pad(mic.frames - 2 * RATE).is_err())
                {
                    // Don't append any more samples after an I/O error. Even
                    // before the first checkpoint, both files may hold audio.
                    let _ = mic.flush();
                    let _ = call.flush();
                    return Err(());
                }
                let progress = mic.frames.max(call.frames);
                if progress >= check {
                    // Stop while the reserve still covers the remaining
                    // padding and both headers. An early return here would
                    // leave the last checkpoint shorter than the WAV file.
                    if reserve().is_err() {
                        break;
                    }
                    check = progress + 30 * RATE;
                }
            }
            Packet::End(frames) => {
                end = Some(frames);
                break;
            }
        }
    }
    let length = end.unwrap_or_default().max(mic.frames).max(call.frames);
    let mic_result = mic.finish(length);
    let call_result = call.finish(length);
    mic_result.and(call_result).map_err(|_| ())?;
    Ok(Saved {
        mic: mic.audio,
        call: call.audio,
        interrupted: end.is_none(),
    })
}

pub(super) struct Tracks {
    input: SyncSender<Packet>,
    writer: JoinHandle<Result<Saved, ()>>,
}

impl Tracks {
    pub(super) fn open(folder: &Path) -> Result<Self, ()> {
        let create = |name: &str| {
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .share_mode(0)
                .open(folder.join(name))
                .map_err(|_| ())?;
            Track::new(file).map_err(|_| ())
        };
        let mic = create("mic.wav")?;
        let call = create("call.wav")?;
        let folder = folder.to_owned();
        // The audio thread never waits for a disk write. Exhausting this bounded
        // queue interrupts capture, rather than silently discarding audio.
        let (input, rx) = mpsc::sync_channel(512);
        let writer = thread::Builder::new()
            .name("meeting-wav".into())
            .spawn(move || write_tracks(mic, call, rx, || space(&folder, 32)))
            .map_err(|_| ())?;
        Ok(Self { input, writer })
    }

    pub(super) fn packet(&self, mic: bool, position: i64, bytes: Vec<u8>) -> Result<(), ()> {
        if bytes.is_empty() || bytes.len() > SILENCE.len() || !bytes.len().is_multiple_of(2) {
            return Err(());
        }
        self.input
            .try_send(Packet::Audio(mic, position, bytes))
            .map_err(|_| ())
    }

    pub(super) fn finish(self, frames: i64) -> Result<Saved, ()> {
        let _ = self.input.send(Packet::End(frames.clamp(0, LIMIT)));
        self.writer.join().map_err(|_| ())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct FaultWriter<'a> {
        output: Cursor<&'a mut Vec<u8>>,
        fail_at: Option<u64>,
    }

    impl Write for FaultWriter<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.fail_at == Some(self.output.position()) {
                self.fail_at = None;
                return Err(io::Error::other("interrupted write"));
            }
            self.output.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.output.flush()
        }
    }

    impl Seek for FaultWriter<'_> {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.output.seek(position)
        }
    }

    fn output(bytes: &mut Vec<u8>, fail_at: Option<u64>) -> Track<FaultWriter<'_>> {
        Track::new(FaultWriter {
            output: Cursor::new(bytes),
            fail_at,
        })
        .unwrap()
    }

    fn check_wav(wav: &[u8], samples: &[u8]) {
        let size = samples.len() as u32;
        assert_eq!(&wav[4..8], &(size + 36).to_le_bytes());
        assert_eq!(&wav[40..44], &size.to_le_bytes());
        assert_eq!(&wav[44..], samples);
    }

    #[test]
    fn failed_packet_seals_both_headers_without_replaying_or_accepting_later_audio() {
        let mut mic = Vec::new();
        let mut call = Vec::new();
        let packets = [
            Packet::Audio(true, 0, vec![1, 0]),
            Packet::Audio(false, 0, vec![2, 0]),
            Packet::Audio(false, 1, vec![3, 0]),
            Packet::Audio(true, 1, vec![4, 0]),
            Packet::End(2),
        ];
        let result = write_tracks(
            output(&mut mic, None),
            output(&mut call, Some(46)),
            packets,
            || Ok(()),
        );
        assert!(result.is_err());
        check_wav(&mic, &[1, 0]);
        check_wav(&call, &[2, 0]);
    }

    #[test]
    fn failed_final_padding_or_header_still_finishes_the_other_track() {
        for fail_at in [46, 40] {
            let mut mic = Vec::new();
            let mut call = Vec::new();
            let packets = [
                Packet::Audio(true, 0, vec![1, 0]),
                Packet::Audio(false, 0, vec![2, 0]),
                Packet::End(2),
            ];
            let result = write_tracks(
                output(&mut mic, Some(fail_at)),
                output(&mut call, None),
                packets,
                || Ok(()),
            );
            assert!(result.is_err());
            check_wav(
                &mic,
                if fail_at == 46 {
                    &[1, 0]
                } else {
                    &[1, 0, 0, 0]
                },
            );
            check_wav(&call, &[2, 0, 0, 0]);
        }
    }

    #[test]
    fn call_progress_checks_space_even_when_mic_lags() {
        let mut mic = Vec::new();
        let mut call = Vec::new();
        let checks = std::cell::Cell::new(0);
        let packets = [
            Packet::Audio(false, 30 * RATE - 1, vec![1, 0]),
            Packet::Audio(true, 30 * RATE - 1, vec![2, 0]),
            Packet::Audio(false, 60 * RATE - 1, vec![3, 0]),
            Packet::Audio(true, 60 * RATE, vec![4, 0]),
            Packet::End(61 * RATE),
        ];
        let saved = write_tracks(
            output(&mut mic, None),
            output(&mut call, None),
            packets,
            || {
                checks.set(checks.get() + 1);
                (checks.get() == 1).then_some(()).ok_or(())
            },
        )
        .unwrap();
        assert_eq!(checks.get(), 2);
        assert!(saved.interrupted && saved.call && saved.mic);
        assert_eq!(mic.len(), 44 + 120 * RATE as usize);
        assert_eq!(call.len(), mic.len());
        assert_eq!(&call[call.len() - 2..], &[3, 0]);
        assert_eq!(&mic[mic.len() - 2..], &[0, 0]);
    }

    #[test]
    fn valid_pcm_header_and_aligned_silence() {
        let mut t = Track::new(Cursor::new(Vec::new())).unwrap();
        t.append(-1, &[2, 0, 3, 0]).unwrap();
        t.append(100, &[4, 0]).unwrap();
        t.append(6, &[7, 0]).unwrap();
        t.flush().unwrap();
        let wav = t.file.into_inner();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[24..28], &16000u32.to_le_bytes());
        assert_eq!(&wav[40..44], &202u32.to_le_bytes());
        assert_eq!(&wav[44..46], &[3, 0]);
        assert!(wav[46..244].iter().all(|&b| b == 0));
        assert_eq!(&wav[244..], &[4, 0]);
        assert!(t.audio);
    }

    #[test]
    fn ignores_small_jitter_and_caps_recording_length() {
        let mut t = Track::new(Cursor::new(Vec::new())).unwrap();
        t.append(0, &[0; 8]).unwrap();
        t.append(30, &[0; 8]).unwrap();
        assert_eq!(t.frames, 8);
        assert!(!t.audio);
        assert!(t.pad(LIMIT + 1).is_err());
    }

    #[test]
    fn low_space_finalizes_both_recordings_through_the_last_accepted_packet() {
        let mut mic = Vec::new();
        let mut call = Vec::new();
        let packets = [
            Packet::Audio(false, 0, vec![1, 0]),
            Packet::Audio(true, 30 * RATE, vec![2, 0]),
            Packet::Audio(false, 31 * RATE, vec![3, 0]),
            Packet::End(32 * RATE),
        ];
        let saved = write_tracks(
            Track::new(Cursor::new(&mut mic)).unwrap(),
            Track::new(Cursor::new(&mut call)).unwrap(),
            packets,
            || Err(()),
        )
        .unwrap();
        assert!(saved.mic && saved.call && saved.interrupted);
        let size = (30 * RATE as u32 + 1) * 2;
        for wav in [&mic, &call] {
            assert_eq!(wav.len(), size as usize + 44);
            assert_eq!(&wav[4..8], &(size + 36).to_le_bytes());
            assert_eq!(&wav[40..44], &size.to_le_bytes());
        }
        assert_eq!(&mic[mic.len() - 2..], &[2, 0]);
        assert_eq!(&call[44..46], &[1, 0]);
        assert!(call[46..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn packet_crossing_eight_hours_keeps_only_the_in_bounds_samples() {
        let mut track = Track::new(Cursor::new(Vec::new())).unwrap();
        // Simulate the file position without allocating eight hours of PCM.
        track.frames = LIMIT - 2;
        track.append(LIMIT - 2, &[1, 0, 2, 0, 3, 0]).unwrap();
        track.append(LIMIT + 160, &[4, 0]).unwrap();
        track.flush().unwrap();
        assert_eq!(track.frames, LIMIT);
        let wav = track.file.into_inner();
        assert_eq!(&wav[44..], &[1, 0, 2, 0]);
        assert_eq!(&wav[40..44], &((LIMIT * 2) as u32).to_le_bytes());
    }
}
