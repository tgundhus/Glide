//! Local spoken answers. Only the isolated reply worker sees the text. The host
//! controls playback, so stopping speech never has to wait for a model load.
use crate::{
    executor,
    synth::{Language, MAX_AUDIO, MAX_BYTES, MAX_UNITS, RATE},
};
use regex::Regex;
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Media::Audio::*,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    System::Threading::CREATE_NO_WINDOW,
};

const POLL: Duration = Duration::from_millis(8);
const RENDER_TIMEOUT: Duration = Duration::from_secs(12);
const IDLE: Duration = Duration::from_secs(120);

// An unmistakable command verb outweighs the audio language guess. Names
// and quoted message bodies must never change that decision.
fn command_prefix(first: &str) -> Option<Language> {
    match first {
        "åpne" | "opne" | "bytt" | "pek" | "klikk" | "trykk" | "forklar" => {
            Some(Language::Norwegian)
        }
        "open" | "launch" | "go" | "point" | "click" | "press" | "explain" => {
            Some(Language::English)
        }
        _ => None,
    }
}

pub(crate) fn spoken_locale(text: &str, detected: Option<Language>) -> Option<Language> {
    use Language::{English, Norwegian};

    let mut words = crate::natural::without_wake(text.trim_start())
        .split_whitespace()
        .peekable();
    words.next_if(|word| {
        let lead = word.trim_end_matches(',');
        lead.eq_ignore_ascii_case("please") || lead.eq_ignore_ascii_case("vennligst")
    });
    let first = words.next().unwrap_or_default().to_lowercase();
    let Some(second) = words.next() else {
        return command_prefix(&first).or(detected);
    };
    // Only the lead-in is a reliable cue. The target may be an English
    // control in a Norwegian request, a person's name or quoted text.
    if let Some(("what" | "who" | "where" | "how" | "why" | "when", "s" | "re" | "ll" | "d")) =
        first.split_once(['\'', '’'])
    {
        return Some(English);
    }
    match first.as_str() {
        "can" | "could" | "will" | "would" if second.eq_ignore_ascii_case("you") => Some(English),
        "kan" | "kunne" | "vil" if second.eq_ignore_ascii_case("du") => Some(Norwegian),
        "hva" | "hvem" | "hvor" | "hvordan" | "hvilken" | "hvilket" | "hvilke" | "hvorfor"
        | "når" | "kva" | "kven" | "korleis" | "søk" | "skriv" | "sjekk" | "vis" | "rull" => {
            Some(Norwegian)
        }
        "what" | "who" | "where" | "how" | "which" | "why" | "when" | "search" | "write"
        | "check" | "show" | "scroll" => Some(English),
        "send" | "reply" | "svar" => {
            let Some(third) = words.next() else {
                return detected;
            };
            let next = second.to_lowercase();
            match (first.as_str(), next.as_str(), third.to_lowercase().as_str()) {
                ("send" | "reply", "to", _) => Some(English),
                ("svar", "til" | "på" | "i", _) => Some(Norwegian),
                ("send", "en", "melding" | "beskjed" | "e-post" | "epost")
                | ("send", "melding" | "beskjed" | "e-post" | "epost", "til") => Some(Norwegian),
                ("send", "a" | "an", "message" | "note" | "email" | "text") => Some(English),
                // In “Send Til a message”, Til is the recipient.
                ("send", "til", "a" | "an" | "the") => detected,
                ("send", "til", _) if matches!(second, "til" | "TIL") => Some(Norwegian),
                _ => detected,
            }
        }
        "gå" | "zoom" | "neste" | "forrige" | "ny" | "next" | "previous" | "new" => {
            let next = second.trim_end_matches(['.', '?', '!']).to_lowercase();
            match (first.as_str(), next.as_str()) {
                ("gå", "til" | "tilbake" | "frem" | "fram") => Some(Norwegian),
                ("neste" | "forrige" | "ny", "fane" | "fanen" | "fanne") => Some(Norwegian),
                ("next" | "previous" | "new", "tab") => Some(English),
                ("zoom", "inn" | "ut") if words.next().is_none() => Some(Norwegian),
                ("zoom", "in" | "out") if words.next().is_none() => Some(English),
                _ => detected,
            }
        }
        _ => command_prefix(&first).or(detected),
    }
}

// Keep ReplyLanguage's whole-word rules. Quoted labels and URLs often use
// another language and the spelling of a person's name isn't a language hint.
fn language(text: &str, fallback: Option<Language>) -> Option<Language> {
    use Language::*;
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"«[^«»]*»|“[^“”]*”|‘[^‘’]*’|"[^"]*"|\B'[^']*'\B|\x60[^\x60]*\x60|(?:https?://|\w+[.@]\w)\S*|windows hello\b|microsoft to do\b|(?P<word>\w+)"#).unwrap()
    });
    // “to” can be an English preposition or a Norwegian number. “min” can
    // mean minutes or a possessive. Neither should switch the voice by itself.
    static NO: LazyLock<HashSet<&str>> = LazyLock::new(|| {
        "hva hvem hvor hvordan hvilken hvilket hvilke hvorfor når kva kven kor korleis kvifor forstår
        jeg eg dere meg deg mitt ditt vil kunne skal blir dette ikke ikkje og eller til fra nå også
        gjerne bare takk tusen hei heisann hjelp hjelpe hyggelig nei heter heiter klokken klokka datoen
        kveld gjør gjøre gjere betyr svar svare svaret snakker snakke norsk engelsk forklare åpne opne
        klart selvfølgelig sjølvsagt spørsmål ferdig åpnet åpner opna opnar finnes fant funnet skjermen
        møte møtet møter møtene avtale avtalen avtaler kalenderen innboksen meldingen meldinga
        ingen ledig opptatt sendt lagret lagra utkast vedlegg sekunder minutter dager uker gjenstår begynner
        mandag tirsdag onsdag torsdag fredag lørdag søndag
        vennligst vær snill velg avbryt stopp tilbake tillbake frem fram neste forrige fane fanen
        opp ned oppover nedover inn ut litt rull skroll oppdater siden søk vis skriv sjekk
        hallo ja dag morgen kan du vi din er var har det den med på så".split_whitespace().collect()
    });
    static EN: LazyLock<HashSet<&str>> = LazyLock::new(|| {
        "what who where how which why when whose can could would should will do does did have has
        you your my me we this that these those the it is are not and or with from
        please thanks thank hello hi hey help welcome yes sure today means answer speak try use english
        good morning evening ready absolutely question select show find search write check
        stop cancel back forward next previous tab page up down out little reload refresh switch
        meeting meetings appointment appointments calendar inbox message messages sent saved
        seconds minutes hours days weeks remaining starts tomorrow monday tuesday wednesday thursday friday saturday sunday
        done opened selected buttons visible in was am".split_whitespace().collect()
    });
    let mut score = 0i32;
    for caps in WORDS.captures_iter(&text.trim().to_lowercase()) {
        let Some(word) = caps.name("word") else {
            continue;
        };
        if word.start() == 0
            && let Some(lang) = command_prefix(word.as_str())
        {
            return Some(lang);
        }
        score += i32::from(NO.contains(word.as_str())) - i32::from(EN.contains(word.as_str()));
    }
    match score {
        1.. => Some(Norwegian),
        ..0 => Some(English),
        0 => fallback,
    }
}

// Prefer the language actually written in the answer. Numbers, product names
// and short replies often have no language signal. A clear command in the
// transcript outranks a conflicting language guess on a short recording.
fn reply_language(question: &str, answer: &str, detected: Option<Language>) -> Option<Language> {
    language(answer, None)
        .or_else(|| crate::questions::requested_language(question))
        .or_else(|| spoken_locale(question, None))
        .or_else(|| language(question, detected))
}

// A destination may contain balanced parentheses. The first unmatched
// close ends the link, even when another parenthetical immediately follows.
fn spoken_labels(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("](") {
        return text.into();
    }
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\[([^\[\]\r\n]*)\]\(\s*(<)?(?:https?://|www\.)").unwrap()
    });
    // A title can wrap to the next line. Never consume a blank line or
    // the start of a separate paragraph when a link is incomplete.
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:(?:[ \t]+|[ \t]*\r?\n[ \t]*)",
            r#"(?:"[^"\r\n]*"|'[^'\r\n]*'|\([^()\r\n]*\)))?"#,
            r"[ \t]*(?:\r?\n[ \t]*)?\)",
        ))
        .unwrap()
    });
    let mut spoken = String::new();
    let mut start = 0;
    for link in LINK.captures_iter(text) {
        let prefix = link.get(0).unwrap();
        if prefix.start() < start {
            continue;
        }
        let tail = &text[prefix.end()..];
        let angle = link.get(2).is_some();
        let mut depth = 0;
        let mut escaped = false;
        let mut end = None;
        for (i, ch) in tail.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' => escaped = true,
                // Inside <...> even unpaired parentheses belong to the URL.
                '>' if angle => {
                    end = TITLE.find(&tail[i + 1..]).map(|m| i + 1 + m.end());
                    break;
                }
                '<' | '\r' | '\n' if angle => break,
                _ if angle => {}
                '(' => depth += 1,
                ')' if depth == 0 => {
                    end = Some(i + 1);
                    break;
                }
                ')' => depth -= 1,
                _ if ch.is_whitespace() => {
                    end = TITLE.find(&tail[i..]).map(|m| i + m.end());
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { continue };
        spoken.push_str(&text[start..prefix.start()]);
        if spoken.ends_with(char::is_alphanumeric) {
            spoken.push(' ');
        }
        spoken.push_str(&link[1]);
        start = prefix.end() + end;
        if text[start..].starts_with(['(', '[']) || text[start..].starts_with(char::is_alphanumeric)
        {
            spoken.push(' ');
        }
    }
    if start == 0 {
        return text.into();
    }
    spoken.push_str(&text[start..]);
    spoken.into()
}

// The worker accepts at most 240 UTF-16 code units per phrase. Prefer a
// sentence boundary, then a space, and never cut a surrogate pair.
fn split_phrases(labels: &str) -> Vec<String> {
    static PLAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}<>\[\]*_\x60]").unwrap());
    // Square brackets can be part of a query, including repeated filters.
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?:https?://|www\.)[^\s<>]+").unwrap());
    let spoken = URL.replace_all(labels, |link: &regex::Captures<'_>| {
        let url = &link[0];
        let mut depth = 0;
        let mut end = 0;
        for (index, ch) in url.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' if depth > 0 => depth -= 1,
                '.' | '!' | '?' | ';' | ':' | ',' | ')' => continue,
                _ => {}
            }
            end = index + ch.len_utf8();
        }
        let core = &url[..end];
        let site = core
            .strip_prefix("www.")
            .or_else(|| core.split_once("://").map(|(_, host)| host))
            .unwrap_or(core);
        let host = site.split(['/', '?', '#']).next().unwrap_or_default();
        let host = host.rsplit('@').next().unwrap_or_default();
        format!("{host}{}", &url[core.len()..])
    });
    let cleaned = PLAIN
        .replace_all(&spoken, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut rest = cleaned.as_str();
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let mut end = rest.len();
        let mut space = None;
        let mut units = 0;
        for (i, c) in rest.char_indices() {
            if units + c.len_utf16() > 230 {
                end = if c == ' ' { i } else { space.unwrap_or(i) };
                break;
            }
            if c == ' ' {
                space = Some(i);
            }
            if (matches!(c, '.' | '!' | '?') || units > 80 && matches!(c, ',' | ';'))
                && rest.as_bytes().get(i + 1) == Some(&b' ')
            {
                end = i + 1;
                break;
            }
            units += c.len_utf16();
        }
        let part = &rest[..end];
        if part.chars().any(char::is_alphanumeric) {
            parts.push(part.to_owned());
        }
        rest = rest[end..].trim_start();
    }
    parts
}

struct Job {
    _resume: Option<Resume>,
    dir: PathBuf,
    language: Language,
    answer: String,
    cancel: Arc<AtomicBool>,
}

// Keep one input stream open, muted from queueing through the last audio buffer.
// Every exit path, including a failed synthesis or a replaced job, releases it.
struct Resume(crate::voice::Gate);
impl Drop for Resume {
    fn drop(&mut self) {
        self.0.pause(false);
    }
}

#[derive(Default)]
struct Playback {
    active: Mutex<bool>,
    quiet: Condvar,
}

#[derive(Default)]
pub struct Speaker {
    pub gate: Option<crate::voice::Gate>,
    // Only the newest request can wait behind an interrupted one.
    pending: Arc<Mutex<Option<Job>>>,
    wake: Option<SyncSender<()>>,
    cancel: Option<Arc<AtomicBool>>,
    playback: Arc<Playback>,
}

impl Speaker {
    pub fn stop(&mut self) {
        self.interrupt();
        // A new microphone command must not capture the end of Glide's
        // reply. Wait only for an active device, never a model or a pipe.
        if let Ok(active) = self.playback.active.lock()
            && *active
        {
            let _ = self.playback.quiet.wait_timeout_while(
                active,
                Duration::from_millis(48),
                |playing| *playing,
            );
        }
    }

    fn interrupt(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        if let Ok(mut pending) = self.pending.lock() {
            pending.take();
        }
    }

    pub fn speak(&mut self, dir: &Path, question: &str, answer: &str, detected: Option<Language>) {
        self.interrupt();
        if !dir.is_absolute()
            || question.len() > 4 * 4096
            || answer.len() > 4 * 4096
            || answer.trim().is_empty()
        {
            return;
        }
        // Hidden citation titles must not decide which voice reads the label.
        let answer = spoken_labels(answer);
        let Some(language) = reply_language(question, &answer, detected) else {
            return;
        };
        if self.wake.is_none() {
            let (tx, rx) = mpsc::sync_channel(1);
            let pending = self.pending.clone();
            let playback = self.playback.clone();
            if thread::Builder::new()
                .name("glide-speech".into())
                .spawn(move || run(rx, pending, playback))
                .is_err()
            {
                return;
            }
            self.wake = Some(tx);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let Ok(mut slot) = self.pending.lock() else {
            return;
        };
        *slot = Some(Job {
            _resume: self.gate.clone().map(|gate| {
                gate.pause(true);
                Resume(gate)
            }),
            dir: dir.to_owned(),
            language,
            answer: answer.into_owned(),
            cancel: cancel.clone(),
        });
        self.cancel = Some(cancel);
        // A full channel means the next wake-up is already guaranteed.
        if let Some(tx) = &self.wake
            && let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(())
        {
            self.wake = None;
            slot.take();
        }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(rx: Receiver<()>, pending: Arc<Mutex<Option<Job>>>, playback: Arc<Playback>) {
    let mut engine: Option<Engine> = None;
    loop {
        match rx.recv_timeout(IDLE) {
            Ok(()) => {}
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                engine = None;
                continue;
            }
        }
        let Some(job) = pending.lock().ok().and_then(|mut slot| slot.take()) else {
            continue;
        };
        let parts = split_phrases(&job.answer);
        if parts.is_empty() || job.cancel.load(Ordering::Acquire) {
            continue;
        }
        if !engine
            .as_mut()
            .is_some_and(|e| e.dir == job.dir && matches!(e.child.try_wait(), Ok(None)))
        {
            engine = Engine::open(&job.dir);
        }
        if let Some(worker) = &engine
            && worker
                .play(job.language, parts, &job.cancel, &playback)
                .is_none()
        {
            // A cancelled or broken exchange must never feed the next answer.
            engine = None;
        }
    }
}

// The Rust worker reads a language byte, a little-endian UTF-8 byte count
// and a phrase. It returns a byte count and mono 16-bit PCM, never a file.
fn exchange(
    writer: &mut impl Write,
    reader: &mut impl Read,
    lang: Language,
    text: &str,
) -> Option<Vec<u8>> {
    if text.is_empty() || text.len() > MAX_BYTES || text.encode_utf16().count() > MAX_UNITS {
        return None;
    }
    let mut packet = Vec::with_capacity(5 + text.len());
    packet.push(lang as u8);
    packet.extend_from_slice(&(text.len() as u32).to_le_bytes());
    packet.extend_from_slice(text.as_bytes());
    writer.write_all(&packet).ok()?;
    writer.flush().ok()?;
    let mut header = [0; 4];
    reader.read_exact(&mut header).ok()?;
    let size = u32::from_le_bytes(header) as usize;
    if !(2..=MAX_AUDIO).contains(&size) || !size.is_multiple_of(2) {
        return None;
    }
    let mut pcm = vec![0; size];
    reader.read_exact(&mut pcm).ok()?;
    Some(pcm)
}

fn receive(audio: &Receiver<Vec<u8>>, cancel: &AtomicBool, deadline: Instant) -> Option<Vec<u8>> {
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if remaining.is_zero() || cancel.load(Ordering::Acquire) {
            return None;
        }
        match audio.recv_timeout(remaining.min(POLL)) {
            Ok(pcm) if !cancel.load(Ordering::Acquire) && Instant::now() < deadline => {
                return Some(pcm);
            }
            Err(RecvTimeoutError::Timeout) => {}
            _ => return None,
        }
    }
}

struct Engine {
    dir: PathBuf,
    child: Child,
    _image: File,
    requests: SyncSender<(Language, String)>,
    audio: Receiver<Vec<u8>>,
}

impl Engine {
    fn open(dir: &Path) -> Option<Self> {
        let pack = dir.join("models/replies/v1");
        let pack = if pack.is_dir() {
            pack
        } else {
            crate::veya::local_app_data()?.join("Clicky/models/replies/v1")
        };
        // Cheap negative check only. The child verifies and locks the entire pack.
        if !pack.join("espeak-ng.dll").is_file() {
            return None;
        }
        // Relaunch this native image only. No executable is selected by the
        // pack or by the runtime directory. Keep the image pinned.
        let app = std::env::current_exe().ok()?;
        if !app.is_absolute() || app.parent()?.join("runtime") != dir {
            return None;
        }
        let image = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&app)
            .ok()?;
        let metadata = image.metadata().ok()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
        let system = executor::system_directory().ok()?;
        let windows = system.parent()?;
        let mut command = Command::new(&app);
        command
            .arg("--reply-engine")
            .current_dir(&system)
            .creation_flags(CREATE_NO_WINDOW)
            .env_clear()
            .env("PATH", &system)
            .env("SystemRoot", windows)
            .env("WINDIR", windows)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for key in ["USERPROFILE", "LOCALAPPDATA", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let (requests, input) = mpsc::sync_channel::<(Language, String)>(1);
        let (output, audio) = mpsc::sync_channel(1);
        let mut engine = Self {
            dir: dir.to_owned(),
            child: command.spawn().ok()?,
            _image: image,
            requests,
            audio,
        };
        let mut writer = engine.child.stdin.take()?;
        let mut reader = engine.child.stdout.take()?;
        // Blocking pipe I/O never owns the child. The coordinator can terminate
        // it on timeout even if a read or write is still pending.
        thread::Builder::new()
            .name("glide-synthesis".into())
            .spawn(move || {
                while let Ok((lang, phrase)) = input.recv() {
                    let Some(pcm) = exchange(&mut writer, &mut reader, lang, &phrase) else {
                        break;
                    };
                    if output.send(pcm).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(engine)
    }

    fn play(
        &self,
        lang: Language,
        parts: Vec<String>,
        cancel: &AtomicBool,
        playback: &Playback,
    ) -> Option<()> {
        let mut player = None;
        for part in parts {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            // Render at most one phrase ahead while WinMM plays the previous one.
            self.requests.try_send((lang, part)).ok()?;
            let pcm = receive(&self.audio, cancel, Instant::now() + RENDER_TIMEOUT)?;
            // Don't touch an audio device until the worker has returned valid PCM.
            let output = match &mut player {
                Some(output) => output,
                None => player.insert(Player::open(playback, cancel)?),
            };
            output.finish(cancel)?;
            output.start(pcm, cancel)?;
        }
        player?.finish(cancel)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

const HEADER: u32 = size_of::<WAVEHDR>() as u32;

struct Buffer {
    header: WAVEHDR,
    pcm: Vec<u8>,
}

struct Player<'a> {
    device: HWAVEOUT,
    buffer: Option<*mut Buffer>,
    deadline: Instant,
    playback: &'a Playback,
}

impl<'a> Player<'a> {
    fn open(playback: &'a Playback, cancel: &AtomicBool) -> Option<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut device = std::ptr::null_mut();
        // SAFETY: Valid out handle and PCM descriptor, no callback.
        if unsafe { waveOutOpen(&mut device, WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) } != 0 {
            return None;
        }
        let player = Self {
            device,
            buffer: None,
            deadline: Instant::now(),
            playback,
        };
        // Serialize registration with stop. If cancellation won the race
        // during device setup, no samples can be submitted afterwards.
        let mut active = playback.active.lock().ok()?;
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        *active = true;
        Some(player)
    }

    fn start(&mut self, pcm: Vec<u8>, cancel: &AtomicBool) -> Option<()> {
        if self.buffer.is_some() || cancel.load(Ordering::Acquire) {
            return None;
        }
        self.deadline =
            Instant::now() + Duration::from_secs(2 + (pcm.len() as u64).div_ceil(2 * RATE as u64));
        let mut slot = Box::new(Buffer {
            header: WAVEHDR::default(),
            pcm,
        });
        slot.header.lpData = slot.pcm.as_mut_ptr();
        slot.header.dwBufferLength = slot.pcm.len() as u32;
        let raw = Box::into_raw(slot);
        // SAFETY: Both allocations stay at fixed addresses. No Rust references
        // to submitted storage are formed until successful unprepare.
        unsafe {
            let header = &raw mut (*raw).header;
            if waveOutPrepareHeader(self.device, header, HEADER) != 0 {
                drop(Box::from_raw(raw));
                return None;
            }
            self.buffer = Some(raw);
            if cancel.load(Ordering::Acquire) || waveOutWrite(self.device, header, HEADER) != 0 {
                return None;
            }
        }
        Some(())
    }

    fn finish(&mut self, cancel: &AtomicBool) -> Option<()> {
        while let Some(raw) = self.buffer {
            if cancel.load(Ordering::Acquire) || Instant::now() >= self.deadline {
                return None;
            }
            // SAFETY: The buffer belongs to this device. WinMM will refuse
            // unprepare while playing and releases ownership on success.
            unsafe {
                match waveOutUnprepareHeader(self.device, &raw mut (*raw).header, HEADER) {
                    WAVERR_STILLPLAYING => thread::sleep(POLL),
                    0 => {
                        self.buffer = None;
                        drop(Box::from_raw(raw));
                    }
                    _ => return None,
                }
            }
        }
        Some(())
    }
}

impl Drop for Player<'_> {
    fn drop(&mut self) {
        // SAFETY: Only this thread owns the output device. Reset interrupts
        // pending playback. Never free storage still held by a faulty driver.
        unsafe {
            if let Some(raw) = self.buffer.take() {
                waveOutReset(self.device);
                if waveOutUnprepareHeader(self.device, &raw mut (*raw).header, HEADER) == 0 {
                    drop(Box::from_raw(raw));
                }
            }
            waveOutClose(self.device);
        }
        if let Ok(mut active) = self.playback.active.lock() {
            *active = false;
            self.playback.quiet.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Language::*;

    fn phrases(text: &str) -> Vec<String> {
        split_phrases(&spoken_labels(text))
    }

    #[test]
    fn choose_the_spoken_language_and_ignore_quoted_controls_and_names() {
        for text in [
            "Hva kan jeg gjøre her?",
            "Korleis kan eg byte fane?",
            "Åpne New Tab",
            "Hva betyr «How do I find the next page?»",
            "Du kan velge “Open the next tab”.",
            "Gå tillbake.",
            "Hei! Can you help? Eg treng hjelp med dette.",
            "Selvfølgelig!",
            "Sjekk https://example.com/how-to/open",
        ] {
            assert_eq!(language(text, Some(English)), Some(Norwegian), "{text}");
        }
        for text in [
            "Open Søk",
            "What's the time in Brønnøysund?",
            "Good morning!",
            "Can you explain “hva kan jeg hjelpe deg med”?",
            "The button is called «Åpne en ny fane».",
        ] {
            assert_eq!(language(text, Some(Norwegian)), Some(English), "{text}");
        }
        for text in [
            "Microsoft Teams",
            "Microsoft To Do",
            "Windows Hello",
            "Åse",
            "https://example.com/how-to/open",
        ] {
            assert_eq!(language(text, None), None);
        }
        assert_eq!(
            language("42.", language("Hva er svaret?", None)),
            Some(Norwegian)
        );
        assert_eq!(
            language("Good morning!", language("Hva er svaret?", None)),
            Some(English)
        );
    }

    #[test]
    fn wake_words_leave_the_command_in_charge_of_the_voice() {
        for (text, expected, wrong) in [
            ("Hei Glide, vis meg New Tab in Edge", Norwegian, English),
            ("Glide, hva er klokka?", Norwegian, English),
            ("Hey, Glide: show me Neste fane og Søk", English, Norwegian),
            ("Glide, please open Kalenderen", English, Norwegian),
            ("Hei Glide, kan du vise meg Open with?", Norwegian, English),
        ] {
            assert_eq!(spoken_locale(text, Some(wrong)), Some(expected), "{text}");
            assert_eq!(
                reply_language(text, "42.", Some(wrong)),
                Some(expected),
                "{text}"
            );
        }
        assert_eq!(spoken_locale("Glide, Will Smith", None), None);
        assert_eq!(spoken_locale("Hi, what a day", None), None);
    }

    #[test]
    fn a_spoken_request_outranks_a_wrong_audio_guess_and_foreign_control_labels() {
        for (question, expected, wrong) in [
            ("Vis meg kalenderen", Norwegian, English),
            ("Hva er klokka?", Norwegian, English),
            ("Vis meg New Tab in Microsoft Edge", Norwegian, English),
            ("Skriv Open the next page", Norwegian, English),
            ("Show me Neste fane og Søk", English, Norwegian),
            ("What does Åpne en ny fane mean?", English, Norwegian),
            ("Write Hei og takk for hjelpen", English, Norwegian),
        ] {
            assert_eq!(
                spoken_locale(question, Some(wrong)),
                Some(expected),
                "{question}"
            );
            assert_eq!(
                reply_language(question, "42.", Some(wrong)),
                Some(expected),
                "{question}"
            );
        }
        assert_eq!(spoken_locale("Will Smith", None), None);
        assert_eq!(spoken_locale("Finn Hansen", None), None);
        assert_eq!(
            reply_language("Hva betyr det?", "The answer is yes.", None),
            Some(English)
        );
    }

    #[test]
    fn message_leads_outweigh_names_and_the_literal_body() {
        for text in [
            "Hei Glide, send en melding til Johan: Can you call me?",
            "SEND MELDING TIL JOHAN",
            "Send til Åse: Open the next tab",
            "Svar på meldingen: What is the time?",
            "Svar i Teams: I can help",
            "Send en epost til Johan",
        ] {
            assert_eq!(
                spoken_locale(text, Some(English)),
                Some(Norwegian),
                "{text}"
            );
            assert_eq!(reply_language(text, "42.", Some(English)), Some(Norwegian));
        }
        for text in [
            "Please send a message to Åse: Jeg kommer snart",
            "Reply to Johan: Hei, hva skjer?",
        ] {
            assert_eq!(
                spoken_locale(text, Some(Norwegian)),
                Some(English),
                "{text}"
            );
            assert_eq!(reply_language(text, "42.", Some(Norwegian)), Some(English));
        }
        for text in [
            "Send Til a message",
            "Send Til my report",
            "Send Åse",
            "Reply to",
        ] {
            assert_eq!(spoken_locale(text, None), None, "{text}");
            assert_eq!(spoken_locale(text, Some(English)), Some(English), "{text}");
        }
    }

    #[test]
    fn short_navigation_commands_use_their_own_language() {
        for (text, expected, wrong) in [
            ("Gå til Calendar", Norwegian, English),
            ("Glide, zoom inn.", Norwegian, English),
            ("ZOOM UT", Norwegian, English),
            ("Neste fane!", Norwegian, English),
            ("Zoom in", English, Norwegian),
            ("Zoom out.", English, Norwegian),
            ("Next tab", English, Norwegian),
        ] {
            assert_eq!(spoken_locale(text, Some(wrong)), Some(expected), "{text}");
            assert_eq!(reply_language(text, "42.", Some(wrong)), Some(expected));
        }
        for name in ["Zoom Inn hotel", "Zoom Support", "New York", "«Neste fane»"] {
            assert_eq!(spoken_locale(name, None), None, "{name}");
        }
    }

    #[test]
    fn english_question_contractions_survive_foreign_controls() {
        for text in [
            "What's Neste fane og Søk?",
            "Hey Glide, how’s Åse?",
            "WHERE’S kalenderen?",
            "Who’ll read the message?",
        ] {
            assert_eq!(
                spoken_locale(text, Some(Norwegian)),
                Some(English),
                "{text}"
            );
            assert_eq!(reply_language(text, "42.", Some(Norwegian)), Some(English));
        }
        assert_eq!(spoken_locale("Will's Calendar", None), None);
        assert_eq!(spoken_locale("«What's next?»", None), None);
    }

    #[test]
    fn explicit_language_followups_set_the_voice_for_ambiguous_answers() {
        use Language::*;
        assert_eq!(
            reply_language("Glide, på   engelsk, takk.", "2026", Some(Norwegian)),
            Some(English)
        );
        assert_eq!(
            reply_language("Hei, Glide — på engelsk, takk!", "2026", Some(Norwegian)),
            Some(English)
        );
        assert_eq!(
            reply_language("Hey Glide: in Norwegian please", "2026", Some(English)),
            Some(Norwegian)
        );
        assert_eq!(
            reply_language("In Norwegian please", "2026", Some(English)),
            Some(Norwegian)
        );
    }

    #[test]
    fn short_answers_use_this_utterances_recognized_language() {
        assert_eq!(
            reply_language("Microsoft Teams?", "42.", Some(Norwegian)),
            Some(Norwegian)
        );
        assert_eq!(
            reply_language("Microsoft Teams?", "42.", Some(English)),
            Some(English)
        );
        assert_eq!(reply_language("Microsoft Teams?", "42.", None), None);
        assert_eq!(
            reply_language("Åpne kalenderen", "Good morning!", Some(Norwegian)),
            Some(English)
        );
        assert_eq!(
            reply_language("Open Teams", "Jeg kan hjelpe.", Some(English)),
            Some(Norwegian)
        );
    }

    #[test]
    fn ambiguous_times_do_not_change_the_conversation_language() {
        for answer in ["To timer.", "15 min.", "14.30", "Microsoft To Do"] {
            assert_eq!(
                reply_language("Hvor lenge varer møtet?", answer, Some(Norwegian)),
                Some(Norwegian),
                "{answer}"
            );
        }
        for answer in ["15 min.", "14:30", "Microsoft To Do"] {
            assert_eq!(
                reply_language("How long is the meeting?", answer, Some(English)),
                Some(English),
                "{answer}"
            );
        }
        assert_eq!(
            reply_language("Hvor lenge varer møtet?", "Two hours.", Some(Norwegian)),
            Some(English)
        );
        assert_eq!(
            reply_language("How long is the meeting?", "To minutter.", Some(English)),
            Some(Norwegian)
        );
        assert_eq!(
            reply_language("Hvor lenge varer møtet?", "To timer.", Some(English)),
            Some(Norwegian)
        );
    }

    #[test]
    fn short_local_replies_survive_a_wrong_auto_language_guess() {
        for answer in [
            "Ingen møter.",
            "Avtalen begynner 14.30.",
            "Åpner innboksen.",
            "42.",
        ] {
            assert_eq!(
                reply_language("Hva står i kalenderen?", answer, Some(English)),
                Some(Norwegian),
                "{answer}"
            );
        }
        assert_eq!(
            reply_language("Microsoft Teams", "Meldingen sendt.", Some(English)),
            Some(Norwegian)
        );
        assert_eq!(
            reply_language("Microsoft Teams", "Meeting starts Monday.", Some(Norwegian)),
            Some(English)
        );
        assert_eq!(
            reply_language("Hva betyr «meeting»?", "42.", Some(English)),
            Some(Norwegian)
        );
    }

    #[test]
    fn spoken_citations_keep_labels_and_skip_paths_and_queries_in_both_languages() {
        let link = format!("https://example.org/guide?reference={}", "a".repeat(800));
        assert_eq!(
            phrases(&format!("Se [veiledningen]({link}). Fortsett til høyre.")),
            ["Se veiledningen.", "Fortsett til høyre."]
        );
        assert_eq!(
            phrases(&format!("See {link}. Then go left.")),
            ["See example.org.", "Then go left."]
        );
        assert_eq!(
            phrases("Les [først](https://example.org/a_(b)) og [så](https://example.org/b)."),
            ["Les først og så."]
        );
        assert_eq!(
            phrases("See www.example.com/docs?q=query, then continue."),
            ["See example.com, then continue."]
        );
        assert_eq!(
            phrases("Open [https://example.com/a?x=42](https://example.com/b)."),
            ["Open example.com."]
        );
    }

    #[test]
    fn wrapped_citation_titles_are_not_read_out_or_joined_to_the_next_word() {
        for title in [
            "\n  \"See the next page\"",
            "\r\n  \"See the next page\"",
            " 'See the next page'",
            " (See the next page)",
        ] {
            let text = format!("Les [her](https://example.org/guide{title})nå.");
            assert_eq!(phrases(&text), ["Les her nå."], "{title:?}");
            let text = format!("Se [her](<https://example.org/a(b>{title}). Ferdig.");
            assert_eq!(phrases(&text), ["Se her.", "Ferdig."], "{title:?}");
        }
        assert_eq!(
            phrases("Les [her](https://example.org/a)først. Deretter [der](https://example.org)."),
            ["Les her først.", "Deretter der."]
        );
        assert_eq!(
            phrases("Read [here](https://example.org/item) (optional)."),
            ["Read here (optional)."]
        );
        let incomplete = "Read [here](https://example.org/item\n\n\"New paragraph\")";
        assert_eq!(spoken_labels(incomplete), incomplete);
    }

    #[test]
    fn a_hidden_citation_title_cannot_switch_the_queued_voice() {
        let (tx, _rx) = mpsc::sync_channel(1);
        let mut speaker = Speaker {
            gate: None,
            wake: Some(tx),
            pending: Default::default(),
            cancel: None,
            playback: Default::default(),
        };
        speaker.speak(
            Path::new(r"C:\Glide\runtime"),
            "Hva er svaret?",
            "[42](https://example.org/item (Here is the answer))",
            Some(English),
        );
        let pending = speaker.pending.lock().unwrap();
        let job = pending.as_ref().unwrap();
        assert_eq!(job.language, Norwegian);
        assert_eq!(job.answer, "42");
    }

    #[test]
    fn spoken_links_preserve_neighboring_words_and_hide_bracketed_queries() {
        assert_eq!(
            phrases("Read [Guide](https://example.org/a)(optional)."),
            ["Read Guide (optional)."]
        );
        assert_eq!(
            phrases("See https://example.org/items?filters[]=red. Then continue."),
            ["See example.org.", "Then continue."]
        );
        assert_eq!(
            phrases(
                "Se [én](https://example.org/a_(b_(c)))[to](https://example.org/?key[]=value)."
            ),
            ["Se én to."]
        );
        assert_eq!(
            phrases(r#"Les [her](<https://example.org/?q[]=v> "Tittel (mer)") nå."#),
            ["Les her nå."]
        );
        assert_eq!(
            phrases("Read [Guide](<https://example.org/a)b?filters=red>)(optional)."),
            ["Read Guide (optional)."]
        );
        assert_eq!(
            phrases(r#"Les [her](<https://example.org/a(b?q[]=red> "Mer") og fortsett."#),
            ["Les her og fortsett."]
        );
        assert_eq!(
            phrases("Read (https://example.org/doc_(part)). Then see www.example.org/a?x[]=42!"),
            ["Read (example.org).", "Then see example.org!"]
        );
    }

    #[test]
    fn phrase_boundaries_are_plain_text_and_utf16_bounded() {
        let text = format!(
            "{}🚀{} Nå er jeg klar. Good morning!",
            "x".repeat(229),
            "x".repeat(255)
        );
        let parts = phrases(&text);
        assert!(
            parts
                .iter()
                .all(|s| (1..=230).contains(&s.encode_utf16().count()))
        );
        assert_eq!(parts[0], "x".repeat(229));
        assert!(parts[1].starts_with('🚀'));
        assert_eq!(parts.last().unwrap(), "Good morning!");
        assert_eq!(
            phrases("[[en]] <audio>\nhei\u{1}\u{2066}"),
            ["en audio hei"]
        );
        assert_eq!(
            phrases("Det er 2.5 timer. Hei!"),
            ["Det er 2.5 timer.", "Hei!"]
        );
        assert!(phrases("... !!!").is_empty());
    }

    #[test]
    fn binary_protocol_uses_utf8_bytes_and_rejects_invalid_pcm_sizes() {
        let mut sent = Vec::new();
        let mut frame = &[2, 0, 0, 0, 7, 8][..];
        assert_eq!(
            exchange(&mut sent, &mut frame, Norwegian, "På"),
            Some(vec![7, 8])
        );
        assert_eq!(sent, [1, 3, 0, 0, 0, b'P', 0xc3, 0xa5]);
        for len in [0, 1, 3, MAX_AUDIO as u32 + 2, u32::MAX] {
            let bytes = len.to_le_bytes();
            assert!(exchange(&mut Vec::new(), &mut bytes.as_slice(), English, "Hi").is_none());
        }
        assert!(exchange(&mut Vec::new(), &mut &[2, 0, 0, 0, 7][..], English, "Hi").is_none());
        assert!(exchange(&mut Vec::new(), &mut &[0][..], English, "Hi").is_none());
        let mut sent = Vec::new();
        assert!(exchange(&mut sent, &mut &[0][..], English, &"🚀".repeat(121)).is_none());
        assert!(sent.is_empty());
    }

    #[test]
    fn never_play_a_cancelled_late_or_disconnected_response() {
        let (tx, rx) = mpsc::sync_channel(1);
        let cancel = AtomicBool::new(true);
        tx.send(vec![0, 0]).unwrap();
        assert!(receive(&rx, &cancel, Instant::now() + RENDER_TIMEOUT).is_none());
        cancel.store(false, Ordering::Release);
        assert!(receive(&rx, &cancel, Instant::now() - POLL).is_none());
        assert_eq!(
            receive(&rx, &cancel, Instant::now() + RENDER_TIMEOUT),
            Some(vec![0, 0])
        );
        assert!(receive(&rx, &cancel, Instant::now() + Duration::from_millis(2)).is_none());
        drop(tx);
        assert!(receive(&rx, &cancel, Instant::now() + RENDER_TIMEOUT).is_none());
    }

    #[test]
    fn replacement_and_stop_discard_queued_answers_without_starting_a_device() {
        let (tx, _rx) = mpsc::sync_channel(1);
        let mut speaker = Speaker {
            gate: None,
            wake: Some(tx),
            pending: Default::default(),
            cancel: None,
            playback: Default::default(),
        };
        let dir = Path::new(r"C:\Glide\runtime");
        speaker.speak(dir, "Hvordan?", "Først", None);
        let first = speaker.cancel.clone().unwrap();
        speaker.speak(dir, "How?", "Second", None);
        assert!(first.load(Ordering::Acquire));
        assert_eq!(
            speaker.pending.lock().unwrap().as_ref().unwrap().answer,
            "Second"
        );
        let second = speaker.cancel.clone().unwrap();
        speaker.stop();
        assert!(second.load(Ordering::Acquire));
        assert!(speaker.pending.lock().unwrap().is_none());
    }
}
