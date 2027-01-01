//! Local microphone sessions and offline speech recognition. Nothing here records to disk.
mod accelerator;
pub(crate) use accelerator::serve as serve_accelerator;
mod continuous;
mod hints;
use crate::synth::Language;
pub(crate) use continuous::{Continuous, Gate};
pub(crate) use hints::Hints;
pub(crate) use meeting::{MeetingDecoder, MeetingPart};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString, c_char, c_void};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE, WAIT_FAILED},
    Media::Audio::*,
    Storage::FileSystem::FILE_SHARE_READ,
    System::{
        LibraryLoader::*,
        Threading::{CreateEventW, WaitForSingleObject},
    },
};

const RATE: usize = 16000;
const FRAME: usize = RATE / 50;
const LIMIT: usize = RATE * 31;
const QUIET: &str = "I couldn't hear a complete command.";
const FAILED: &str = "Speech recognition failed. Check Downloads.";
const MIC: &str = "Check your default microphone and Windows microphone permissions.";
const STOPPED: &str = "Stopped";
const VERIFY: &str = "Speech files failed verification. Reinstall the matching speech pack.";
const BUSY: &str = "Speech recognition is busy.";

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Pack {
    model: PathBuf,
    library: PathBuf,
    mode: String,
}

impl Pack {
    pub(crate) fn uses_hints(&self) -> bool {
        self.mode != "fast"
    }

    pub(crate) fn is_turbo(&self) -> bool {
        self.mode.starts_with("turbo-")
    }
}

pub(crate) const TURBO: (&str, u64, &str) = (
    "ggml-large-v3-turbo-q8_0.bin",
    874188075,
    "317EB69C11673C9DE1E1F0D459B253999804EC71AC4C23C17ECF5FBE24E259A1",
);
pub(crate) const SMALL: (&str, u64, &str) = (
    "ggml-small-q8_0.bin",
    264464607,
    "49C8FB02B65E6049D5FA6C04F81F53B867B5EC9540406812C643F177317F779F",
);
pub(crate) const WHISPER_DLLS: &[(&str, &str)] = &[
    (
        "ggml-base-whisper.dll",
        "E6C362421B6D5A5C1B52341F88D3D72764DE29F05141748CC3FAAD2F6348063F",
    ),
    (
        "ggml-cpu-whisper.dll",
        "480A23AFC6DEEA301C5CDA66CF462FA2F2EB7FF9BCA63B8F4F933A0E8DC5D4DD",
    ),
    (
        "ggml-whisper.dll",
        "2E0AC238C2BC178A5C1F09B3BDE2421904B191BCE1CC1C13DC64309CA3B9CB36",
    ),
    (
        "whisper.dll",
        "07EC2FAC4946005BA7380F2C2E9CCFA3AD23007592D074AA698ED5DF6BFB4938",
    ),
];
pub(crate) const VULKAN_DLLS: &[(&str, &str)] = &[
    (
        "ggml-base-whisper.dll",
        "0FAFF6AB28A1E10DFC7319DC92608259D1F68AACB897B8DBFF60323DCE46BCB8",
    ),
    (
        "ggml-cpu-whisper.dll",
        "98120D5EBB99BEB37A319D9DE624FFDB61BFE528A9829F9A6A1A55AF3DAB06C5",
    ),
    (
        "ggml-vulkan-whisper.dll",
        "E325725C18B88BED00443A2CA4AC3D6FDB7587FB055B52C623DF3B04E87FB039",
    ),
    (
        "ggml-whisper.dll",
        "4566056B3A710FFDF89C7627AA3AB7A73FB0F78374E14F13198628DCBF27CC2D",
    ),
    (
        "whisper.dll",
        "56FE7C2E626FC0C981E87638D3E8C8BEC39DE8877636AC885929212B81DDB9ED",
    ),
];
pub(crate) const VOSK_DLLS: &[(&str, &str)] = &[
    (
        "libgcc_s_seh-1.dll",
        "E16DE83D48247CDE2581EC36279102DDA00B7D7B36558CAD72164E3C4CAAE0A4",
    ),
    (
        "libstdc++-6.dll",
        "1766F6E252410086C26400AB085E017E7AD5E8993F3D19DDA87A13A1E978F0A2",
    ),
    (
        "libwinpthread-1.dll",
        "5B60907DF42009F1BA437E7F2A6278651BE97F4993869105D8A31086138E4570",
    ),
    (
        "libvosk.dll",
        "9EE0301E8C29BA7E2219E99664BCB687FE2575D0379B76B3D0BE39CCC0112038",
    ),
];
pub(crate) const VOSK_FILES: &[(&str, &str)] = &[
    (
        "am/final.mdl",
        "75370A0137F9DAF8F469DEDD7DAA4513AE7A621F03240C6E512E2B50B656A7B6",
    ),
    (
        "conf/mfcc.conf",
        "1E2228006D01D805AD1C267FEE9F79709CA87AC51BD82B0E3F5C69BA543F0FC4",
    ),
    (
        "conf/model.conf",
        "8F14CB1EEB07C762C371DB648C6BE688D347236155CA0F64FB13B6567A8CE81F",
    ),
    (
        "graph/disambig_tid.int",
        "9AD87CC166D0998F08F758F47A6223A120DFFFCBEE805C4849C3AA5E6BB3C0FC",
    ),
    (
        "graph/Gr.fst",
        "023C8B7E30704A9E37765C635C252E608A02F361235BF94ABDCF2A5225D85B20",
    ),
    (
        "graph/HCLr.fst",
        "5CAAFBA3081E1646545AC6BFF0DD7A318E53DCBDC86F237909CE1D2AC1293D34",
    ),
    (
        "graph/phones/word_boundary.int",
        "DA199D9C991E0E84681DDBB34627B915B26302D50A8FDAA23C51E2BC3A50B5C3",
    ),
    (
        "ivector/final.dubm",
        "8C5D7DD69D2122313BAAF19F61F35DD3FA18B70C62AC0687E311E1C46E6DACA7",
    ),
    (
        "ivector/final.ie",
        "3F37FAF90C375B9E4740B569398B5829ED9CC07D19BE6D441F72C3B71D7EFCC6",
    ),
    (
        "ivector/final.mat",
        "DDD83586DC5F928CDA8738B922C85FFE38FC789CB5F9151A712CA12F37265382",
    ),
    (
        "ivector/global_cmvn.stats",
        "33BE09AFCC80059847A275C3D043B51F1AB954C7C2438DDBBF4745E8BA144FF9",
    ),
    (
        "ivector/online_cmvn.conf",
        "A2F3571754B64297CB7EFB2E7CA3DF61995C5A45FCBB97188F90613552BB2DFE",
    ),
    (
        "ivector/splice.conf",
        "9F0C5F7C82D18EAF25D8BCE470EFA9F7741F88411FE428774BC0A9BB69A24756",
    ),
];

pub(crate) fn status(dir: &Path) -> &'static str {
    let Some(pack) = crate::profile::Profile::read()
        .ok()
        .and_then(|p| installed(dir, &p))
    else {
        return "Set up in Downloads";
    };
    accelerator::status(&pack)
}

pub(crate) fn installed(dir: &Path, profile: &crate::profile::Profile) -> Option<Pack> {
    if !dir.is_absolute() {
        return None;
    }
    let models = crate::veya::local_app_data()?.join(r"Clicky\models");
    let setting = match profile.value.get("VoiceMode") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(value.as_str()?).filter(|mode| !mode.is_empty()),
    };
    if let Some(pack) = whisper_pack(dir, &models, setting) {
        return Some(pack);
    }
    if !allow_vosk(setting, crate::downloads::recommend::english_ui()) {
        return None;
    }
    let model = std::env::var_os("CLICKY_VOICE_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| models.join("vosk-model-small-en-us-0.15"));
    (model.is_absolute() && files_present(dir, VOSK_DLLS) && files_present(&model, VOSK_FILES))
        .then(|| Pack {
            model,
            library: dir.to_owned(),
            mode: "fast".to_owned(),
        })
}

fn files_present(dir: &Path, files: &[(&str, &str)]) -> bool {
    files.iter().all(|(file, _)| {
        dir.join(file)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
    })
}

fn allow_vosk(setting: Option<&str>, english_ui: bool) -> bool {
    setting == Some("fast") || (setting.is_none() && english_ui)
}

fn whisper_modes(setting: Option<&str>, supported: bool) -> Option<impl Iterator<Item = &str>> {
    if !supported {
        return None;
    }
    let (first, fallback) = match setting {
        None => ("turbo-auto", Some("auto")),
        Some(mode @ ("turbo-auto" | "turbo-en" | "turbo-no" | "auto" | "en" | "no")) => {
            (mode, None)
        }
        _ => return None,
    };
    Some(std::iter::once(first).chain(fallback))
}

pub(crate) fn whisper_pack(dir: &Path, models: &Path, setting: Option<&str>) -> Option<Pack> {
    if !dir.is_absolute() {
        return None;
    }
    let modes = whisper_modes(setting, crate::downloads::recommend::whisper_supported())?;
    let library = dir.join(r"runtimes\win-x64");
    if !files_present(&library, WHISPER_DLLS) {
        return None;
    }
    for mode in modes {
        let (name, size, _) = if mode.starts_with("turbo-") {
            TURBO
        } else {
            SMALL
        };
        for model in [dir.join("models").join(name), models.join(name)] {
            if model
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() == size)
            {
                return Some(Pack {
                    model,
                    library,
                    mode: mode.to_owned(),
                });
            }
        }
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Transcript {
    pub(crate) text: String,
    pub(crate) language: Option<Language>,
}

#[derive(Clone, Copy)]
pub enum Progress {
    Listening,
    Paused,
    Stopped,
    Transcribing,
}

// Abandon both the queued warm-up and the decode on every early return,
// including a silent press or a microphone that failed to open.
#[derive(Default)]
struct DecodeGuard(Arc<AtomicBool>);

impl Drop for DecodeGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub fn listen(
    pack: Pack,
    stop: &AtomicBool,
    cancel: &AtomicBool,
    hints: Hints,
    progress: impl Fn(Progress) -> Result<(), &'static str>,
) -> Result<(Transcript, bool), String> {
    if stop.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) {
        return Err(STOPPED.into());
    }
    // Load alongside capture, so a cold model doesn't drop the first words.
    let tx = decoder();
    let aborted = DecodeGuard::default();
    tx.try_send(Job::Warm(pack.clone(), aborted.0.clone()))
        .map_err(|_| BUSY)?;
    let mut scope = hints.scope;
    let pcm = capture(stop, cancel, &mut scope, &progress)?;
    if !speech(&pcm) {
        return Err(QUIET.into());
    }
    progress(Progress::Transcribing)?;
    let (reply, rx) = mpsc::channel();
    tx.try_send(Job::Decode {
        pack,
        pcm,
        hints: hints.bound(scope),
        aborted: aborted.0.clone(),
        reply,
    })
    .map_err(|_| BUSY)?;
    let start = Instant::now();
    loop {
        let result = rx.recv_timeout(Duration::from_millis(15));
        if cancel.load(Ordering::Acquire) || start.elapsed() > Duration::from_secs(40) {
            return Err(STOPPED.into());
        }
        continuous::observe(&mut scope, continuous::foreground);
        match result {
            Ok(out) => {
                return out
                    .map(|line| (line, scope.is_some()))
                    .map_err(String::from);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(FAILED.into()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

enum Job {
    Warm(Pack, Arc<AtomicBool>),
    Decode {
        pack: Pack,
        pcm: Vec<i16>,
        hints: Hints,
        aborted: Arc<AtomicBool>,
        reply: mpsc::Sender<Result<Transcript, &'static str>>,
    },
}

type DecoderCache = Option<(Pack, Result<accelerator::Decoder, &'static str>)>;

fn warm(
    model: &mut DecoderCache,
    pack: Pack,
    aborted: &AtomicBool,
    load: impl FnOnce(&Pack, &AtomicBool) -> Result<accelerator::Decoder, &'static str>,
) {
    if aborted.load(Ordering::Acquire)
        || matches!(model.as_ref(), Some((current, Ok(engine))) if current == &pack && !matches!(engine, accelerator::Decoder::Reset))
    {
        return;
    }
    drop(model.take());
    let loaded = load(&pack, aborted);
    if !aborted.load(Ordering::Acquire) {
        *model = Some((pack, loaded));
    }
}

// Only this thread owns native recognition objects. No decoder context is
// shared across threads. Retain model weights only briefly between commands.
fn decoder() -> &'static mpsc::SyncSender<Job> {
    static QUEUE: OnceLock<mpsc::SyncSender<Job>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(continuous::CAPACITY);
        std::thread::spawn(move || {
            let mut model = None;
            loop {
                match rx.recv_timeout(Duration::from_secs(120)) {
                    Ok(Job::Warm(pack, aborted)) => {
                        warm(&mut model, pack, &aborted, accelerator::Decoder::load);
                    }
                    Ok(Job::Decode {
                        pack,
                        pcm,
                        hints,
                        aborted,
                        reply,
                    }) => {
                        if aborted.load(Ordering::Acquire) {
                            continue;
                        }
                        if model.is_none() {
                            warm(
                                &mut model,
                                pack.clone(),
                                &aborted,
                                accelerator::Decoder::load,
                            );
                        }
                        let result = match &mut model {
                            Some((current, loaded)) if *current == pack => match loaded {
                                Ok(engine) => {
                                    let hints = hints.for_decode(&aborted, &pack.mode);
                                    engine.recognize(&pack, &pcm, &aborted, &hints)
                                }
                                Err(code) => Err(*code),
                            },
                            _ => Err(FAILED),
                        };
                        let _ = reply.send(result);
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => model = None,
                }
            }
        });
        tx
    })
}

// At least 100 ms of varying signal. Ignore silence, isolated pops and steady noise.
fn speech(pcm: &[i16]) -> bool {
    let (mut active, mut peak, mut total) = (0i64, 0i64, 0i64);
    for frame in pcm.as_chunks::<FRAME>().0 {
        let energy: i64 = frame.iter().map(|&s| i64::from(s).pow(2)).sum();
        if energy > 24 * 24 * FRAME as i64 {
            active += 1;
            peak = peak.max(energy);
            total += energy;
        }
    }
    active >= 5 && peak * active >= total * 2
}

// A held key can add many seconds of silence. Skip only near-zero edges,
// retaining half a second around even very quiet sounds and all inner pauses.
// Meeting segments keep their original sample offsets.
fn command_audio(pcm: &[i16]) -> &[i16] {
    const PAD: usize = RATE / 2;
    if pcm.len() <= RATE {
        return pcm;
    }
    let audible = |s: &i16| s.unsigned_abs() > 8;
    let Some(first) = pcm.iter().position(audible) else {
        return pcm;
    };
    let last = pcm.iter().rposition(audible).unwrap_or(first);
    let start = first.saturating_sub(PAD).min(pcm.len() - RATE);
    let end = (last + 1 + PAD).max(start + RATE).min(pcm.len());
    &pcm[start..end]
}

const HEADER: u32 = size_of::<WAVEHDR>() as u32;
const BUFFERS: usize = 8;
struct Buffer {
    header: WAVEHDR,
    pcm: [i16; FRAME],
}

struct Recorder {
    input: HWAVEIN,
    event: HANDLE,
    // Neither field of a submitted buffer may be borrowed until WinMM releases it.
    buffers: Vec<*mut Buffer>,
    next: usize,
}
impl Recorder {
    fn open() -> Result<Self, &'static str> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // SAFETY: unnamed auto-reset event. Owned until waveInClose.
        let event = unsafe { CreateEventW(null(), 0, 0, null()) };
        if event.is_null() {
            return Err(MIC);
        }
        let mut device = Self {
            input: null_mut(),
            event,
            buffers: Vec::with_capacity(BUFFERS),
            next: 0,
        };
        // SAFETY: valid out handle, fixed PCM format and callback event, both owned here.
        if unsafe {
            waveInOpen(
                &mut device.input,
                WAVE_MAPPER,
                &format,
                event as usize,
                0,
                CALLBACK_EVENT,
            )
        } != 0
        {
            device.input = null_mut();
            return Err(MIC);
        }
        for _ in 0..BUFFERS {
            let slot = Box::into_raw(Box::new(Buffer {
                header: WAVEHDR::default(),
                pcm: [0; FRAME],
            }));
            device.buffers.push(slot);
            // SAFETY: unique stable allocation, not yet submitted to WinMM.
            unsafe {
                (*slot).header.lpData = (&raw mut (*slot).pcm).cast();
                (*slot).header.dwBufferLength = (FRAME * 2) as u32;
            }
            device.submit(slot)?;
        }
        // SAFETY: the device owns all queued buffers and the event is live.
        if unsafe { waveInStart(device.input) } != 0 {
            return Err(MIC);
        }
        Ok(device)
    }

    fn submit(&self, slot: *mut Buffer) -> Result<(), &'static str> {
        // SAFETY: each slot is prepared only after being returned. The allocation remains live until Drop.
        unsafe {
            let h = &raw mut (*slot).header;
            (*h).dwBytesRecorded = 0;
            (*h).dwFlags = 0;
            if waveInPrepareHeader(self.input, h, HEADER) != 0
                || waveInAddBuffer(self.input, h, HEADER) != 0
            {
                return Err(MIC);
            }
        }
        Ok(())
    }

    fn collect(&mut self, pcm: &mut Vec<i16>, finish: bool) -> Result<(), &'static str> {
        // SAFETY: waveInReset returns all pending buffers synchronously, including a partial last frame.
        if finish && unsafe { waveInReset(self.input) } != 0 {
            return Err(MIC);
        }
        for _ in 0..self.buffers.len() {
            let slot = self.buffers[self.next];
            // SAFETY: WinMM releases exclusive access only after successful unprepare.
            unsafe {
                match waveInUnprepareHeader(self.input, &raw mut (*slot).header, HEADER) {
                    WAVERR_STILLPLAYING if !finish => break,
                    0 => {}
                    _ => return Err(MIC),
                }
                let count = (*slot).header.dwBytesRecorded as usize;
                if count > FRAME * 2 || !count.is_multiple_of(2) || pcm.len() + count / 2 > LIMIT {
                    return Err(MIC);
                }
                pcm.extend_from_slice(&(&(*slot).pcm)[..count / 2]);
            }
            self.next = (self.next + 1) % self.buffers.len();
            if !finish {
                self.submit(slot)?;
            }
        }
        Ok(())
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        // SAFETY: on a driver error, leak any buffer or event still owned by WinMM
        // rather than release storage that might still receive asynchronous writes.
        unsafe {
            if !self.input.is_null() {
                waveInReset(self.input);
                for slot in self.buffers.drain(..) {
                    if waveInUnprepareHeader(self.input, &raw mut (*slot).header, HEADER) == 0 {
                        drop(Box::from_raw(slot));
                    }
                }
                if waveInClose(self.input) != 0 {
                    return;
                }
            }
            CloseHandle(self.event);
        }
    }
}
// The driver can take time to open. A release during startup must not
// advertise a live microphone after the user has already stopped it.
fn start_capture<T>(
    open: impl FnOnce() -> Result<T, &'static str>,
    stopped: impl Fn() -> bool,
    progress: impl FnOnce(Progress) -> Result<(), &'static str>,
) -> Result<T, &'static str> {
    if stopped() {
        return Err(STOPPED);
    }
    let device = open()?;
    if stopped() {
        return Err(STOPPED);
    }
    progress(Progress::Listening)?;
    Ok(device)
}

fn capture(
    stop: &AtomicBool,
    cancel: &AtomicBool,
    scope: &mut continuous::Scope,
    progress: impl FnOnce(Progress) -> Result<(), &'static str>,
) -> Result<Vec<i16>, &'static str> {
    let mut device = start_capture(
        Recorder::open,
        || cancel.load(Ordering::Acquire) || stop.load(Ordering::Acquire),
        progress,
    )?;
    let start = Instant::now();
    let mut pcm = Vec::with_capacity(RATE * 2);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(STOPPED);
        }
        if start.elapsed() >= Duration::from_secs(31) {
            return Err("Command too long. Try a shorter phrase.");
        }
        continuous::observe(scope, continuous::foreground);
        if stop.load(Ordering::Acquire) {
            device.collect(&mut pcm, true)?;
            return Ok(pcm);
        }
        // SAFETY: this thread owns the event through device.
        if unsafe { WaitForSingleObject(device.event, 12) } == WAIT_FAILED {
            return Err(MIC);
        }
        device.collect(&mut pcm, false)?;
    }
}

// Pin the selected speech runtime and hold file locks until the loader has
// resolved its imports. Never search the current directory, PATH or a profile.
fn verified(path: &Path, digest: &str) -> Result<File, &'static str> {
    if !path.is_absolute() {
        return Err(VERIFY);
    }
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|_| VERIFY)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 131072];
    loop {
        let n = file.read(&mut buffer).map_err(|_| VERIFY)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    if format!("{:X}", hash.finalize()) != digest {
        return Err(VERIFY);
    }
    Ok(file)
}

fn pin(dir: &Path, files: &[(&str, &str)]) -> Result<Vec<File>, &'static str> {
    files
        .iter()
        .map(|(name, hash)| verified(&dir.join(name), hash))
        .collect()
}

struct Library(HMODULE);
impl Library {
    fn open(dir: &Path, files: &[(&str, &str)]) -> Result<Self, &'static str> {
        let _pinned = pin(dir, files)?;
        let path = dir.join(files.last().ok_or(VERIFY)?.0);
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: The absolute path is terminated and all bundled speech DLLs
        // have the expected hashes. Restrict loader lookup to bundled files and Windows.
        let module = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(FAILED);
        }
        // GGML retains OpenMP and thread-local callbacks after whisper_free.
        // Keep the verified code mapped for the process lifetime. The model
        // and its large working buffers still drop on idle or a mode change.
        let mut pinned = null_mut();
        // SAFETY: module is the address of a loaded image held by this thread.
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                module.cast(),
                &mut pinned,
            )
        };
        if ok == 0 || pinned != module {
            drop(Self(module));
            return Err(FAILED);
        }
        Ok(Self(module))
    }
    fn address(&self, name: &CStr) -> Result<unsafe extern "system" fn() -> isize, &'static str> {
        // SAFETY: self owns the library and name is a terminated symbol.
        unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }.ok_or(VERIFY)
    }
}
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this is the only owner, all context handles were freed first.
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

type Handle = *mut c_void;
type Text = *const c_char;
type Free = unsafe extern "C" fn(Handle);
struct Context(Handle, Free);
impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: one owned, non-null context and its matching free function.
        unsafe {
            (self.1)(self.0);
        }
    }
}

struct Model {
    context: Context,
    lib: Library,
}

// The x64 whisper.cpp 1.8.5 C ABI passes this aggregate by value. Preserve all
// defaults and padding outside the named fields. Do not use with another build.
// https://github.com/ggml-org/whisper.cpp/blob/v1.8.5/include/whisper.h
#[repr(C)]
struct Params {
    strategy: i32,
    threads: i32,
    window: [i32; 3],
    translate: bool,
    no_context: bool,
    no_timestamps: bool,
    single_segment: bool,
    print: [bool; 4],
    token_timestamps: bool,
    thresholds: [f32; 2],
    max_len: i32,
    split_on_word: bool,
    max_tokens: i32,
    debug: bool,
    audio_ctx: i32,
    tdrz: bool,
    suppress_regex: Text,
    initial_prompt: Text,
    carry_prompt: bool,
    prompt_tokens: *const i32,
    n_tokens: i32,
    language: Text,
    detect_only: bool,
    suppress_blank: bool,
    suppress_nst: bool,
    temperature: f32,
    penalties: [f32; 2],
    temperature_inc: f32,
    fallback: [f32; 3],
    best_of: i32,
    beam_size: i32,
    patience: f32,
    callbacks: [Handle; 6],
    abort: Option<unsafe extern "C" fn(Handle) -> bool>,
    abort_data: Handle,
    filters: [Handle; 2],
    grammar: Handle,
    rule_count: usize,
    start_rule: usize,
    grammar_penalty: f32,
    vad: bool,
    vad_model: Text,
    vad_params: [u32; 6],
}
const _: () = {
    assert!(size_of::<Params>() == 304);
    assert!(std::mem::offset_of!(Params, audio_ctx) == 56);
    assert!(std::mem::offset_of!(Params, initial_prompt) == 72);
    assert!(std::mem::offset_of!(Params, carry_prompt) == 80);
    assert!(std::mem::offset_of!(Params, language) == 104);
    assert!(std::mem::offset_of!(Params, abort) == 208);
};

unsafe extern "C" fn aborted(data: Handle) -> bool {
    // SAFETY: installed only for synchronous whisper_full, with a live AtomicBool.
    unsafe { (*data.cast::<AtomicBool>()).load(Ordering::Acquire) }
}
unsafe extern "C" fn quiet(_: i32, _: Text, _: Handle) {}

// Resolve only fixed function names from each pinned x64 C library.
macro_rules! bind {
    ($lib:expr, $name:literal, $ty:ty) => {{
        let symbol = $lib.address($name)?;
        // SAFETY: call sites supply the concrete ABI signature for this fixed export.
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(symbol) }
    }};
}

mod meeting;
impl Model {
    fn load(pack: &Pack) -> Result<Self, &'static str> {
        Self::load_backend(pack, false)
    }

    fn load_backend(pack: &Pack, gpu: bool) -> Result<Self, &'static str> {
        let fast = pack.mode == "fast";
        let mut model = pack.model.clone();
        let _files = if fast {
            pin(&pack.model, VOSK_FILES)?
        } else {
            if !crate::downloads::recommend::whisper_supported() {
                return Err("Whisper requires AVX2, FMA and F16C.");
            }
            let (name, size, digest) = if pack.is_turbo() { TURBO } else { SMALL };
            // A damaged same-size installer copy must not mask a verified repair
            // from Downloads. Keep the selected model locked during startup.
            let locked = verified(&model, digest).or_else(|_| {
                let local = crate::veya::local_app_data()
                    .ok_or(VERIFY)?
                    .join("Clicky/models")
                    .join(name);
                if local == model
                    || !local
                        .metadata()
                        .is_ok_and(|m| m.is_file() && m.len() == size)
                {
                    return Err(VERIFY);
                }
                model = local;
                verified(&model, digest)
            })?;
            vec![locked]
        };
        let path = CString::new(model.to_str().ok_or(FAILED)?).map_err(|_| FAILED)?;
        let files = if fast {
            VOSK_DLLS
        } else if gpu {
            VULKAN_DLLS
        } else {
            WHISPER_DLLS
        };
        let lib = Library::open(&pack.library, files)?;
        type Init = unsafe extern "C" fn(Text) -> Handle;
        let (init, free) = if fast {
            let level = bind!(lib, c"vosk_set_log_level", unsafe extern "C" fn(i32));
            // SAFETY: Vosk accepts a negative log level to disable logging.
            unsafe {
                level(-1);
            }
            (
                bind!(lib, c"vosk_model_new", Init),
                bind!(lib, c"vosk_model_free", Free),
            )
        } else {
            let version = bind!(lib, c"whisper_version", unsafe extern "C" fn() -> Text);
            let set = bind!(
                lib,
                c"whisper_log_set",
                unsafe extern "C" fn(unsafe extern "C" fn(i32, Text, Handle), Handle)
            );
            // SAFETY: the version string is owned by this pinned module. The callback is static.
            unsafe {
                let v = version();
                if v.is_null() || CStr::from_ptr(v) != c"1.8.5" {
                    return Err(VERIFY);
                }
                set(if gpu { accelerator::detect } else { quiet }, null_mut());
            }
            (
                bind!(lib, c"whisper_init_from_file", Init),
                bind!(lib, c"whisper_free", Free),
            )
        };
        // SAFETY: locked local model path is a terminated UTF-8 string for the duration of this call.
        let raw = unsafe { init(path.as_ptr()) };
        if raw.is_null() {
            return Err(FAILED);
        }
        Ok(Self {
            context: Context(raw, free),
            lib,
        })
    }
    fn recognize(
        &mut self,
        mode: &str,
        pcm: &[i16],
        cancel: &AtomicBool,
        hints: &Hints,
    ) -> Result<Transcript, &'static str> {
        if cancel.load(Ordering::Acquire) {
            return Err(STOPPED);
        }
        let pcm = command_audio(pcm);
        let text = if mode == "fast" {
            self.vosk(pcm, cancel)?
        } else {
            self.decode_whisper(mode, pcm, cancel, None, hints)?
        };
        if cancel.load(Ordering::Acquire) {
            return Err(STOPPED);
        }
        if !valid_text(&text) || mode != "fast" && hints.echoed(&text) {
            return Err(QUIET);
        }
        let language = match mode.trim_start_matches("turbo-") {
            "no" => Some(Language::Norwegian),
            "en" | "fast" => Some(Language::English),
            _ => crate::reply::spoken_locale(
                &text,
                match meeting::detected(self).ok().as_deref() {
                    Some("no" | "nb" | "nn") => Some(Language::Norwegian),
                    Some("en") => Some(Language::English),
                    _ => None,
                },
            ),
        };
        Ok(Transcript { text, language })
    }
    fn vosk(&mut self, pcm: &[i16], cancel: &AtomicBool) -> Result<String, &'static str> {
        let new = bind!(
            self.lib,
            c"vosk_recognizer_new",
            unsafe extern "C" fn(Handle, f32) -> Handle
        );
        let release = bind!(self.lib, c"vosk_recognizer_free", Free);
        let accept = bind!(
            self.lib,
            c"vosk_recognizer_accept_waveform_s",
            unsafe extern "C" fn(Handle, *const i16, i32) -> i32
        );
        type ResultFn = unsafe extern "C" fn(Handle) -> Text;
        let result = bind!(self.lib, c"vosk_recognizer_result", ResultFn);
        let finish = bind!(self.lib, c"vosk_recognizer_final_result", ResultFn);
        // SAFETY: fresh recognizer per utterance, live model and library, valid 16 kHz
        // mono frames. Copy JSON text before calling the recognizer again.
        unsafe {
            let raw = new(self.context.0, RATE as f32);
            if raw.is_null() {
                return Err(FAILED);
            }
            let rec = Context(raw, release);
            let mut text = String::new();
            let mut append = |out: Text| -> Result<(), &'static str> {
                if out.is_null() {
                    return Err(FAILED);
                }
                let v: serde_json::Value =
                    serde_json::from_slice(CStr::from_ptr(out).to_bytes()).map_err(|_| FAILED)?;
                let part = v["text"].as_str().ok_or(FAILED)?.trim();
                if !part.is_empty() {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(part);
                }
                Ok(())
            };
            for frame in pcm.chunks(RATE / 10) {
                if cancel.load(Ordering::Acquire) {
                    return Err(STOPPED);
                }
                match accept(rec.0, frame.as_ptr(), frame.len() as i32) {
                    0 => {}
                    1 => append(result(rec.0))?,
                    _ => return Err(FAILED),
                }
            }
            append(finish(rec.0))?;
            Ok(text)
        }
    }
    fn decode_whisper(
        &mut self,
        mode: &str,
        pcm: &[i16],
        cancel: &AtomicBool,
        mut meeting: Option<&mut Vec<MeetingPart>>,
        hints: &Hints,
    ) -> Result<String, &'static str> {
        let defaults = bind!(
            self.lib,
            c"whisper_full_default_params",
            unsafe extern "C" fn(i32) -> Params
        );
        let run = bind!(
            self.lib,
            c"whisper_full",
            unsafe extern "C" fn(Handle, Params, *const f32, i32) -> i32
        );
        let count = bind!(
            self.lib,
            c"whisper_full_n_segments",
            unsafe extern "C" fn(Handle) -> i32
        );
        let phrase = bind!(
            self.lib,
            c"whisper_full_get_segment_text",
            unsafe extern "C" fn(Handle, i32) -> Text
        );
        let silence = bind!(
            self.lib,
            c"whisper_full_get_segment_no_speech_prob",
            unsafe extern "C" fn(Handle, i32) -> f32
        );
        let tokens = bind!(
            self.lib,
            c"whisper_full_n_tokens",
            unsafe extern "C" fn(Handle, i32) -> i32
        );
        let score = bind!(
            self.lib,
            c"whisper_full_get_token_p",
            unsafe extern "C" fn(Handle, i32, i32) -> f32
        );
        let peak = pcm
            .iter()
            .map(|s| s.unsigned_abs())
            .max()
            .unwrap_or(1)
            .max(1);
        let gain = (8192.0 / f32::from(peak)).clamp(1.0, 16.0) / 32768.0;
        let samples: Vec<f32> = pcm.iter().map(|&x| f32::from(x) * gain).collect();
        let ctx = self.context.0;
        let mut text = String::new();
        // The native call borrows the prompt only for this decode. Never seed
        // a meeting or store the vocabulary with resident model weights.
        let prompt = if meeting.is_none() {
            hints.prompt(mode)
        } else {
            None
        };
        // SAFETY: the pinned runtime exports the exact ABI above. Only this thread
        // uses ctx. The cancellation token and 16 kHz PCM remain live through the
        // synchronous decode. Validate segment/token indexes before reading results.
        unsafe {
            let mut params = defaults(0);
            params.threads =
                std::thread::available_parallelism().map_or(2, |n| n.get().min(8)) as i32;
            params.no_context = true;
            params.initial_prompt = prompt.as_ref().map_or(null(), |s| s.as_ptr());
            params.carry_prompt = false;
            params.translate = false;
            params.print = [false; 4];
            params.temperature = 0.;
            params.temperature_inc = 0.;
            params.abort = Some(aborted);
            params.abort_data = std::ptr::from_ref(cancel).cast_mut().cast();
            params.language = match mode.trim_start_matches("turbo-") {
                "no" => c"no".as_ptr(),
                "en" => c"en".as_ptr(),
                _ => null(),
            };
            params.detect_only = false;
            if !params.language.is_null() {
                params.audio_ctx = ((samples.len() + 15999) / 320).clamp(256, 1500) as i32;
            }
            if run(ctx, params, samples.as_ptr(), samples.len() as i32) != 0 {
                return Err(FAILED);
            }
            let n = count(ctx);
            if !(1..=256).contains(&n) {
                return Err(QUIET);
            }
            let reader = if meeting.is_some() {
                Some(meeting::Reader::new(self)?)
            } else {
                None
            };
            for i in 0..n {
                let p = silence(ctx, i);
                let k = tokens(ctx, i);
                if !(1..=2048).contains(&k) {
                    return Err(QUIET);
                }
                let avg = (0..k).map(|j| score(ctx, i, j)).sum::<f32>() / k as f32;
                let clear = (0.0..0.6).contains(&p) && (0.35..=1.0).contains(&avg);
                let part = phrase(ctx, i);
                if part.is_null() {
                    return Err(FAILED);
                }
                let line = CStr::from_ptr(part).to_str().map_err(|_| FAILED)?.trim();
                if let (Some(parts), Some(reader)) = (&mut meeting, &reader) {
                    if let Some(part) = reader.segment(ctx, i, pcm.len(), line, clear) {
                        parts.push(part);
                    }
                    continue;
                }
                if !clear || line.starts_with(['[', '(', '♪', '♫']) {
                    return Err(QUIET);
                }
                if line.is_empty() {
                    continue;
                }
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(line);
            }
        }
        Ok(text)
    }
}

fn valid_text(text: &str) -> bool {
    if text.trim().is_empty()
        || text.encode_utf16().count() > 4096
        || text.chars().any(char::is_control)
    {
        return false;
    }
    let chars: Vec<_> = text.chars().collect();
    !(1..=40.min(chars.len() / 6)).any(|n| chars.windows(6 * n).any(|w| w[n..] == w[..5 * n]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_locale_trusts_a_clear_opening_verb_over_conflicting_audio() {
        use crate::reply::spoken_locale;
        use Language::{English, Norwegian};
        assert_eq!(
            spoken_locale("Åpne i inboxen og les den siste meldingen.", Some(English)),
            Some(Norwegian)
        );
        assert_eq!(
            spoken_locale("Open Kalenderen", Some(Norwegian)),
            Some(English)
        );
        assert_eq!(
            spoken_locale("Send til Åse: Open the link", Some(Norwegian)),
            Some(Norwegian)
        );
        assert_eq!(
            spoken_locale("Could you show me my inbox?", None),
            Some(English)
        );
        assert_eq!(
            spoken_locale("Kan du åpne Teams?", Some(English)),
            Some(Norwegian)
        );
        assert_eq!(spoken_locale("Will Smith", None), None);
        assert_eq!(spoken_locale("Åse Lindvik", None), None);
    }

    #[test]
    fn best_installed_skips_unusable_whisper_and_only_falls_back_for_english() {
        assert!(
            whisper_modes(None, true)
                .unwrap()
                .eq(["turbo-auto", "auto"])
        );
        assert!(whisper_modes(None, false).is_none());
        assert!(allow_vosk(None, true));
        assert!(!allow_vosk(None, false));
    }

    #[test]
    fn explicit_speech_settings_never_switch_engines_or_languages() {
        for mode in ["auto", "en", "no", "turbo-auto", "turbo-en", "turbo-no"] {
            assert!(whisper_modes(Some(mode), true).unwrap().eq([mode]));
            assert!(whisper_modes(Some(mode), false).is_none());
            assert!(!allow_vosk(Some(mode), true));
        }
        assert!(whisper_modes(Some("fast"), true).is_none());
        assert!(allow_vosk(Some("fast"), false));
        assert!(whisper_modes(Some("unknown"), true).is_none());
        assert!(!allow_vosk(Some("unknown"), true));
    }

    #[test]
    fn rejects_noise_and_single_clicks() {
        let mut pcm = vec![0; FRAME * 8];
        assert!(!speech(&pcm));
        pcm[0] = i16::MIN;
        assert!(!speech(&pcm));
        pcm.fill(800);
        assert!(!speech(&pcm));
        pcm[FRAME..FRAME * 2].fill(6000);
        assert!(speech(&pcm));
    }
    #[test]
    fn held_key_silence_does_not_hide_short_commands_or_internal_pauses() {
        let mut pcm = vec![0; RATE * 12];
        pcm[RATE * 7] = 9;
        pcm[RATE * 8] = i16::MIN;
        pcm[RATE * 9 - 1] = -9;
        assert_eq!(
            command_audio(&pcm),
            &pcm[RATE * 7 - RATE / 2..RATE * 9 + RATE / 2]
        );
        let mut edges = vec![0; RATE * 2];
        edges[0] = 9;
        assert_eq!(command_audio(&edges), &edges[..RATE]);
        edges.reverse();
        assert_eq!(command_audio(&edges), &edges[RATE..]);
        assert_eq!(command_audio(&edges[..FRAME]), &edges[..FRAME]);
    }
    #[test]
    fn loops_and_controls_cannot_become_commands() {
        assert!(valid_text("Åpne kalenderen min"));
        assert!(!valid_text("ja ".repeat(6).as_str()));
        assert!(!valid_text("open\nnotepad"));
        assert!(!valid_text("   "));
    }
    #[test]
    fn canceled_press_never_opens_input() {
        let yes = AtomicBool::new(true);
        let no = AtomicBool::new(false);
        let unexpected =
            |_| -> Result<(), &'static str> { panic!("cancelled input cannot report listening") };
        assert_eq!(
            capture(&no, &yes, &mut None, unexpected).unwrap_err(),
            STOPPED
        );
        assert_eq!(
            capture(&yes, &no, &mut None, unexpected).unwrap_err(),
            STOPPED
        );
    }

    #[test]
    fn held_voice_commands_lose_bound_hints_after_any_target_change() {
        let origin = Some((41, 72));
        for changed in [None, Some((42, 72)), Some((41, 73))] {
            let hints = Hints::default().bound(origin);
            let mut scope = hints.scope;
            continuous::observe(&mut scope, || origin);
            assert_eq!(scope, origin);
            continuous::observe(&mut scope, || changed);
            continuous::observe(&mut scope, || panic!("already invalidated"));
            assert!(hints.bound(scope).scope.is_none());
        }
    }

    #[test]
    fn readiness_follows_driver_start_and_skips_failed_or_released_capture() {
        let started = std::cell::Cell::new(false);
        let ready = std::cell::Cell::new(0);
        let report = |phase| {
            assert!(started.get() && matches!(phase, Progress::Listening));
            ready.set(ready.get() + 1);
            Ok(())
        };
        assert_eq!(
            start_capture(|| Err::<(), _>(MIC), || false, report),
            Err(MIC)
        );
        let open = || {
            started.set(true);
            Ok(())
        };
        assert_eq!(start_capture(open, || started.get(), report), Err(STOPPED));
        assert_eq!(ready.get(), 0);
        started.set(false);
        start_capture(open, || false, report).unwrap();
        assert_eq!(ready.get(), 1);
    }

    #[test]
    #[ignore = "requires local Vosk and Whisper Small packs; synthetic PCM, no microphone"]
    fn local_cpu_abi() {
        let models = crate::veya::local_app_data().unwrap().join("Clicky/models");
        let mut pack = Pack {
            library: PathBuf::from(std::env::var_os("GLIDE_TEST_VOSK_DIR").unwrap()),
            model: models.join("vosk-model-small-en-us-0.15"),
            mode: "fast".to_owned(),
        };
        let cancel = AtomicBool::new(false);
        let silence = vec![0i16; RATE];
        let mut model = Model::load(&pack).expect("Vosk");
        assert_eq!(model.vosk(&silence, &cancel).unwrap(), "");
        drop(model);
        pack.library = PathBuf::from(std::env::var_os("GLIDE_TEST_WHISPER_DIR").unwrap());
        pack.model = models.join(SMALL.0);
        pack.mode = "no".to_owned();
        let mut model = Model::load(&pack).expect("Whisper");
        let result = model.decode_whisper(&pack.mode, &silence, &cancel, None, &Hints::default());
        assert!(matches!(result, Ok(_) | Err(QUIET)));
        drop(model);
        // Reopen in the same process. An unloaded CPU backend can leave
        // outstanding native thread callbacks after dropping its first context.
        let mut model = Model::load(&pack).expect("Whisper reload");
        assert!(matches!(
            model.decode_whisper("auto", &silence, &cancel, None, &Hints::default()),
            Ok(_) | Err(QUIET)
        ));
    }

    #[test]
    #[ignore = "requires local speech models and synthetic GLIDE_TEST_SPEECH_PCM"]
    fn synthetic_command() {
        // Little-endian mono 16 kHz i16 PCM, 'Open my calendar for today.'
        let path = std::env::var_os("GLIDE_TEST_SPEECH_PCM").unwrap();
        let pcm: Vec<i16> = std::fs::read(path)
            .unwrap()
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(i16::from_le_bytes)
            .collect();
        assert!(speech(&pcm));
        let models = crate::veya::local_app_data().unwrap().join("Clicky/models");
        let cancel = AtomicBool::new(false);
        for (name, mode, dir) in [
            ("vosk-model-small-en-us-0.15", "fast", "GLIDE_TEST_VOSK_DIR"),
            (SMALL.0, "auto", "GLIDE_TEST_WHISPER_DIR"),
            (TURBO.0, "turbo-auto", "GLIDE_TEST_WHISPER_DIR"),
        ] {
            let pack = Pack {
                model: models.join(name),
                mode: mode.into(),
                library: PathBuf::from(std::env::var_os(dir).unwrap()),
            };
            let mut model = Model::load(&pack).expect("local speech model");
            let text = model
                .recognize(mode, &pcm, &cancel, &Hints::default())
                .expect("synthetic command");
            assert_eq!(text.language, Some(Language::English), "{mode}");
            assert_eq!(
                text.text.trim_end_matches('.').to_lowercase(),
                "open my calendar for today",
                "{mode}"
            );
            if mode == "auto" {
                let mut parts = Vec::new();
                model
                    .decode_whisper(mode, &pcm, &cancel, Some(&mut parts), &Hints::default())
                    .expect("meeting decoding");
                assert!(!parts.is_empty());
                assert!(parts.iter().all(|p| p.language == "en"
                    && p.start_ms < p.end_ms
                    && p.end_ms <= pcm.len() as u64 * 1000 / RATE as u64
                    && !p.text.is_empty()));
            }
        }
    }
}
