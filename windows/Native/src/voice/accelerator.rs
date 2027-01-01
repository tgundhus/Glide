//! Optional Whisper Vulkan backend. GPU libraries use the CPU DLL names,
//! so only the child loads them. Local speech is the only operation a
//! failed exchange can repeat. The child cannot accept commands or paths.
mod child;
#[cfg(test)]
mod tests;

use super::{
    FAILED, Handle, Hints, LIMIT, Language, Model, Pack, QUIET, STOPPED, Text, Transcript,
    VULKAN_DLLS, files_present, valid_text, whisper_pack,
};
use child::Worker;
use std::{
    ffi::CStr,
    io::{self, Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const SUBDIR: &str = "vulkan-win-x64";
const MODES: [&str; 6] = ["auto", "en", "no", "turbo-auto", "turbo-en", "turbo-no"];
const STARTUP: Duration = Duration::from_secs(14);
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);
static GPU_ACTIVE: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);

// Never start a worker just to answer a status request.
pub(super) fn status(pack: &Pack) -> &'static str {
    if !pack.uses_hints() {
        "Vosk · CPU"
    } else if READY.load(Ordering::Acquire) {
        "Whisper · GPU worker running"
    } else if UNAVAILABLE.load(Ordering::Acquire) {
        "Whisper · CPU fallback"
    } else if eligible(pack) {
        "Whisper · GPU check on use"
    } else {
        "Whisper · CPU"
    }
}

// whisper.cpp 1.8.5 can load the Vulkan library and silently use its CPU
// backend. Accept only an actual GPU selection. Never retain native logs.
pub(super) unsafe extern "C" fn detect(_: i32, text: Text, _: Handle) {
    if !text.is_null() {
        // SAFETY: whisper_log_set passes a terminated string for the callback.
        let message = unsafe { CStr::from_ptr(text) }.to_bytes();
        if message.starts_with(b"whisper_backend_init_gpu: using Vulkan") {
            GPU_ACTIVE.store(true, Ordering::Release);
        }
    }
}

fn eligible(pack: &Pack) -> bool {
    pack.uses_hints()
        && !UNAVAILABLE.load(Ordering::Acquire)
        && std::env::var_os("GLIDE_SPEECH_CPU").is_none()
        && pack
            .library
            .parent()
            .is_some_and(|dir| files_present(&dir.join(SUBDIR), VULKAN_DLLS))
}

pub(super) enum Decoder {
    Local(Model),
    Accelerated(Worker),
    Reset,
}

// Only a real device failure should disable Vulkan for the process.
// A cancelled handshake is just the end of that listening period.
fn start_or_fallback<T>(
    cancel: &AtomicBool,
    unavailable: &AtomicBool,
    start: impl FnOnce(&AtomicBool) -> Result<T, ()>,
    fallback: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    if cancel.load(Ordering::Acquire) {
        return Err(STOPPED);
    }
    let result = start(cancel);
    if cancel.load(Ordering::Acquire) {
        return Err(STOPPED);
    }
    match result {
        Ok(value) => Ok(value),
        Err(()) => {
            unavailable.store(true, Ordering::Release);
            fallback()
        }
    }
}

impl Decoder {
    pub(super) fn load(pack: &Pack, cancel: &AtomicBool) -> Result<Self, &'static str> {
        let cpu = || {
            if cancel.load(Ordering::Acquire) {
                return Err(STOPPED);
            }
            Model::load(pack).map(Self::Local)
        };
        if !eligible(pack) {
            return cpu();
        }
        start_or_fallback(
            cancel,
            &UNAVAILABLE,
            |token| {
                Worker::start()
                    .and_then(|w| initialize(w, &pack.mode, token))
                    .map(Self::Accelerated)
            },
            cpu,
        )
    }

    pub(super) fn recognize(
        &mut self,
        pack: &Pack,
        pcm: &[i16],
        cancel: &AtomicBool,
        hints: &Hints,
    ) -> Result<Transcript, &'static str> {
        if cancel.load(Ordering::Acquire) {
            return Err(STOPPED);
        }
        if matches!(self, Self::Reset) {
            *self = Self::load(pack, cancel)?;
        }
        if let Self::Accelerated(worker) = self {
            let frame = encode(pcm, hints).ok_or(FAILED)?;
            let timeout = Duration::from_secs(9 + pcm.len() as u64 / super::RATE as u64 / 3);
            let result = worker
                .exchange(frame, cancel, timeout)
                .and_then(|data| transcript(&data, hints));
            if let Ok(answer) = result {
                return if cancel.load(Ordering::Acquire) {
                    Err(STOPPED)
                } else {
                    answer.ok_or(QUIET)
                };
            }
            *self = Self::Reset;
            if cancel.load(Ordering::Acquire) {
                return Err(STOPPED);
            }
            UNAVAILABLE.store(true, Ordering::Release);
            *self = Self::Local(Model::load(pack)?);
        }
        match self {
            Self::Local(model) => model.recognize(&pack.mode, pcm, cancel, hints),
            _ => Err(FAILED),
        }
    }
}

fn initialize(mut worker: Worker, mode: &str, cancel: &AtomicBool) -> Result<Worker, ()> {
    let code = MODES.iter().position(|m| *m == mode).ok_or(())?;
    if worker.exchange(vec![code as u8], cancel, STARTUP)? != b"GPU" {
        return Err(());
    }
    READY.store(true, Ordering::Release);
    Ok(worker)
}

// A session is bound to one verified model and language. Each subsequent
// frame is a length-prefixed vocabulary followed by little-endian mono PCM.
fn encode(pcm: &[i16], hints: &Hints) -> Option<Vec<u8>> {
    let words = hints.words().as_bytes();
    if words.len() > 200 || !(1..=LIMIT).contains(&pcm.len()) {
        return None;
    }
    let mut frame = Vec::with_capacity(1 + words.len() + pcm.len() * 2);
    frame.push(words.len() as u8);
    frame.extend_from_slice(words);
    for sample in pcm {
        frame.extend_from_slice(&sample.to_le_bytes());
    }
    Some(frame)
}

fn decode(frame: &[u8]) -> Option<(Hints, Vec<i16>)> {
    let (&n, data) = frame.split_first()?;
    let (words, raw) = data.split_at_checked(n as usize)?;
    let hints = Hints::from_words(std::str::from_utf8(words).ok()?)?;
    let (pairs, tail) = raw.as_chunks::<2>();
    if !tail.is_empty() || !(1..=LIMIT).contains(&pairs.len()) {
        return None;
    }
    Some((
        hints,
        pairs.iter().copied().map(i16::from_le_bytes).collect(),
    ))
}

fn transcript(data: &[u8], hints: &Hints) -> Result<Option<Transcript>, ()> {
    if data == [255] {
        return Ok(None);
    }
    let (&code, raw) = data.split_first().ok_or(())?;
    let language = match code {
        0 => None,
        1 => Some(Language::Norwegian),
        2 => Some(Language::English),
        _ => return Err(()),
    };
    let text = std::str::from_utf8(raw).map_err(|_| ())?;
    if !valid_text(text) || hints.echoed(text) {
        return Err(());
    }
    Ok(Some(Transcript {
        language,
        text: text.to_owned(),
    }))
}

fn receive(reader: &mut impl Read, max: usize) -> Result<Option<Vec<u8>>, ()> {
    let mut header = [0; 4];
    if reader.read(&mut header[..1]).map_err(|_| ())? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..]).map_err(|_| ())?;
    let size = u32::from_le_bytes(header) as usize;
    if !(1..=max).contains(&size) {
        return Err(());
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data).map_err(|_| ())?;
    Ok(Some(data))
}

fn send(writer: &mut impl Write, payload: &[u8]) -> Result<(), ()> {
    writer
        .write_all(&(payload.len() as u32).to_le_bytes())
        .and_then(|_| writer.write_all(payload))
        .and_then(|_| writer.flush())
        .map_err(|_| ())
}

pub(crate) fn serve(dir: &Path) -> Result<(), ()> {
    use windows_sys::{
        Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        core::w,
    };
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let first = receive(&mut input, 1)?.ok_or(())?;
    let mode = *MODES.get(first[0] as usize).ok_or(())?;
    let models = crate::veya::local_app_data()
        .ok_or(())?
        .join("Clicky/models");
    let mut pack = whisper_pack(dir, &models, Some(mode)).ok_or(())?;
    pack.library = dir.join("runtimes").join(SUBDIR);
    // SAFETY: Only use the Windows system Vulkan loader. Its reference
    // remains live for the entire lifetime of this single-purpose process.
    let loader = unsafe {
        LoadLibraryExW(
            w!("vulkan-1.dll"),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if loader.is_null() {
        return Err(());
    }
    let mut model = Model::load_backend(&pack, true).map_err(|_| ())?;
    if !GPU_ACTIVE.load(Ordering::Acquire) {
        return Err(());
    }
    send(&mut output, b"GPU")?;
    while let Some(frame) = receive(&mut input, 201 + LIMIT * 2)? {
        let (hints, pcm) = decode(&frame).ok_or(())?;
        match model.recognize(mode, &pcm, &AtomicBool::new(false), &hints) {
            Ok(line) => {
                let mut response = vec![line.language.map_or(0, |lang| lang as u8)];
                response.extend_from_slice(line.text.as_bytes());
                send(&mut output, &response)?;
            }
            Err(QUIET) => send(&mut output, &[255])?,
            Err(_) => return Err(()),
        }
    }
    Ok(())
}
