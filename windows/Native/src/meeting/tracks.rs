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

    fn append(&mut self, mut position: i64, bytes: &[u8]) -> io::Result<()> {
        if self.frames > 0 && self.frames.abs_diff(position) < (RATE / 200) as u64 {
            position = self.frames;
        }
        self.pad(position)?;
        let overlap = self.frames.abs_diff(position);
        if overlap >= (bytes.len() / 2) as u64 {
            return Ok(());
        }
        let rest = &bytes[overlap as usize * 2..];
        self.audio |= rest.iter().any(|&b| b != 0);
        self.write(rest)
    }
}

enum Packet {
    Audio(bool, i64, Vec<u8>),
    End(i64),
}

pub(super) struct Tracks {
    input: SyncSender<Packet>,
    writer: JoinHandle<Result<(bool, bool), ()>>,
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
        let mut mic = create("mic.wav")?;
        let mut call = create("call.wav")?;
        let folder = folder.to_owned();
        // The audio thread never waits for a disk write. Exhausting this bounded
        // queue interrupts capture, rather than silently discarding audio.
        let (input, rx) = mpsc::sync_channel(512);
        let writer = thread::Builder::new()
            .name("meeting-wav".into())
            .spawn(move || {
                let mut check = 30 * RATE;
                let mut end = 0;
                while let Ok(packet) = rx.recv() {
                    match packet {
                        Packet::Audio(local, pos, bytes) => {
                            let track = if local { &mut mic } else { &mut call };
                            track.append(pos, &bytes).map_err(|_| ())?;
                            if local {
                                call.pad(mic.frames - 2 * RATE).map_err(|_| ())?;
                            }
                            if mic.frames >= check {
                                space(&folder, 32)?;
                                check = mic.frames + 30 * RATE;
                            }
                        }
                        Packet::End(frames) => {
                            end = frames;
                            break;
                        }
                    }
                }
                let length = end.max(mic.frames).max(call.frames);
                mic.pad(length).and_then(|_| mic.flush()).map_err(|_| ())?;
                call.pad(length)
                    .and_then(|_| call.flush())
                    .map_err(|_| ())?;
                Ok((mic.audio, call.audio))
            })
            .map_err(|_| ())?;
        Ok(Self { input, writer })
    }

    pub(super) fn packet(&self, mic: bool, position: i64, bytes: &[u8]) -> Result<(), ()> {
        if bytes.is_empty() || bytes.len() > SILENCE.len() || !bytes.len().is_multiple_of(2) {
            return Err(());
        }
        self.input
            .try_send(Packet::Audio(mic, position, bytes.to_vec()))
            .map_err(|_| ())
    }

    pub(super) fn finish(self, frames: i64) -> Result<(bool, bool), ()> {
        let _ = self.input.send(Packet::End(frames.clamp(0, LIMIT)));
        self.writer.join().map_err(|_| ())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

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
}
