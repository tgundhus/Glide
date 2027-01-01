//! Private local decisions. Only a label from the caller's catalog can come back.
use crate::executor::{spawn_verified, verified_file};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::{
    System::Com::CoTaskMemFree,
    UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath},
};

const LIMIT: usize = 65_536;
const MAX_ID: u64 = (1 << 53) - 1;
const CLOSED: &str = "The local Veya worker stopped.";
const INVALID: &str = "Invalid local Veya reply.";
const CANCELLED: &str = "Cancelled.";
const INVALID_REQUEST: &str = "Invalid local Veya request.";

// Microsoft.ML.OnnxRuntime 1.30.0, win-x64 CPU. Model files are the same INT8
// exports checked by the installer. Hold read locks until the worker is ready.
pub(crate) const RUNTIME: &str = "7E39E2BDBBA836D98071EF28620735BA36A47C554CF794585269AECC50FAB0DA";
type Manifest = &'static [(&'static str, u64, &'static str)];
pub(crate) const ENGLISH: Manifest = &[
    (
        "model.onnx",
        4_156_055,
        "4E1C800655A07EED0A7C651297F240911530F8B24C1FC3DAD57F37F2A726D5B4",
    ),
    (
        "model.onnx.data",
        595_172_352,
        "627E84B68CA65A3108F63BAB52E0C8C0164E3DC275A68378FAA08992B1678A32",
    ),
    (
        "tokenizer/tokenizer.json",
        3_583_228,
        "6C8AAA9A542084F2457EAB775D4EEB51F92A70C0FD9DE28D5EDB0DDEC3C08D30",
    ),
    (
        "rl_agent_config.json",
        745,
        "AE287B56BBCF5F8C4F4541AE9DFD00C914C4C48B940B8398C3058AF37BA92BBD",
    ),
];
pub(crate) const MULTILINGUAL: Manifest = &[
    (
        "rl_agent_config.json",
        472,
        "25061739243B617AD88D1219BA6F8A9C86C5881CA28DF024FA2D9B3B2FCC30C6",
    ),
    (
        "model.onnx",
        2_524_018,
        "4C90DB12DD1C6B29810BA11AF7C17A43437411EF5543D5874B79B15F5CB37079",
    ),
    (
        "model.onnx.data",
        922_526_720,
        "A7F514435AE6D1E23D6A4005325FA65BCE54552C9183C67253CC5A675EF9968A",
    ),
    (
        "tokenizer/tokenizer.json",
        34_363_188,
        "609D8F4C067CD3950F88594C5A802616CEA245823836EF5848EE4FC40AAB5B6F",
    ),
];

pub fn local_app_data() -> Option<PathBuf> {
    // SAFETY: The current user's known folder is returned as a null-terminated
    // CoTaskMem string. Copy its code units before releasing the allocation.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DONT_VERIFY, None).ok()?;
        let result = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        Some(PathBuf::from(result))
    }
}

fn checkpoint_path(dir: &Path, name: &str, variable: &str) -> Option<PathBuf> {
    let custom = std::env::var_os(variable).filter(|s| !s.to_string_lossy().trim().is_empty());
    let bundled = dir.join("models/veya").join(name);
    let path = if let Some(custom) = custom {
        PathBuf::from(custom)
    } else if bundled.is_dir() {
        bundled
    } else {
        local_app_data()
            .map(|p| p.join("Clicky/models/veya").join(name))
            .filter(|p| p.is_dir())
            .unwrap_or(bundled)
    };
    (path.is_absolute() && path.is_dir()).then_some(path)
}

fn verify_model(path: &Path, manifest: Manifest) -> Option<Vec<File>> {
    manifest
        .iter()
        .map(|&(file, size, hash)| verified_file(&path.join(file), hash, Some(size)).ok())
        .collect()
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Frame {
    Ready {
        ready: bool,
        version: u32,
    },
    Cleared {
        id: u64,
        cleared: bool,
    },
    Selection {
        id: u64,
        model: String,
        cached: bool,
        passes: u32,
        reason: String,
        choice: String,
        confidence: f64,
        margin: f64,
    },
    Abstention {
        id: u64,
        model: String,
        cached: bool,
        passes: u32,
        reason: String,
    },
    Failed {
        id: u64,
        error: String,
    },
}

impl Frame {
    fn id(&self) -> u64 {
        match self {
            Self::Ready { .. } => 0,
            Self::Cleared { id, .. }
            | Self::Selection { id, .. }
            | Self::Abstention { id, .. }
            | Self::Failed { id, .. } => *id,
        }
    }

    fn decision(
        self,
        options: &[(String, String)],
        min: f64,
        anonymous: bool,
        multilingual: bool,
        language: Option<crate::synth::Language>,
    ) -> Result<Option<String>, &'static str> {
        use crate::synth::Language;
        let valid = |model: &str, hit: bool| {
            // Explicit hints take precedence when both checkpoints are installed.
            let routed = match model {
                "english" => !multilingual || language != Some(Language::Norwegian),
                "multilingual" => multilingual && language != Some(Language::English),
                _ => false,
            };
            routed && (!anonymous || !hit)
        };
        match self {
            Self::Selection {
                model,
                cached,
                passes: 1,
                reason,
                choice,
                confidence,
                margin,
                ..
            } if valid(&model, cached)
                && reason == "selected"
                && (min..=1.0).contains(&confidence)
                && margin > 0.
                && margin <= 1.
                && options.iter().any(|(label, _)| *label == choice) =>
            {
                Ok(Some(choice))
            }
            Self::Abstention {
                model,
                cached,
                passes: 1,
                reason,
                ..
            } if valid(&model, cached)
                && matches!(
                    reason.as_str(),
                    "no_match"
                        | "low_confidence"
                        | "low_margin"
                        | "conflict"
                        | "invalid_output"
                        | "truncated"
                ) =>
            {
                Ok(None)
            }
            Self::Failed { error, .. }
                if matches!(error.as_str(), "invalid_request" | "inference_failed") =>
            {
                Err("Veya could not evaluate this request.")
            }
            _ => Err(INVALID),
        }
    }
}

fn frame(input: &mut BufReader<impl Read>, id: u64) -> Option<Frame> {
    let mut line = Vec::new();
    (&mut *input)
        .take((LIMIT + 2) as u64)
        .read_until(b'\n', &mut line)
        .ok()?;
    if line.pop() != Some(b'\n') || !input.buffer().is_empty() {
        return None;
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.len() > LIMIT {
        return None;
    }
    let reply: Frame = serde_json::from_slice(&line).ok()?;
    (reply.id() == id).then_some(reply)
}

struct Job {
    id: u64,
    line: Vec<u8>,
    reply: SyncSender<Frame>,
}

pub struct Client {
    worker: Child,
    jobs: SyncSender<Job>,
    id: u64,
    anonymous: bool,
    multilingual: bool,
    #[cfg(test)]
    pub last_route: Option<(String, bool, String)>,
}

pub fn open(dir: &Path, hash: &str, anonymous: bool) -> Result<Client, String> {
    if !dir.is_absolute() {
        return Err("Expected an absolute Glide path.".into());
    }
    let runtime = dir.join("onnxruntime.dll");
    let _dll = verified_file(&runtime, RUNTIME, Some(16_462_648))
        .map_err(|_| "Glide's local runtime does not match this build.")?;
    let english = checkpoint_path(dir, "english", "CLICKY_VEYA_MODEL")
        .ok_or("Install Veya from Downloads.")?;
    // Hash the independent checkpoints concurrently. Both sets of file locks
    // must survive the ready handshake, even if the background task finishes first.
    let other = checkpoint_path(dir, "multilingual", "CLICKY_VEYA_MULTILINGUAL");
    let (english_files, second) = thread::scope(|scope| {
        let verify_other = || {
            let path = other.as_ref()?;
            Some((path, verify_model(path, MULTILINGUAL)?))
        };
        let task = other.as_ref().and_then(|_| {
            thread::Builder::new()
                .name("Veya model verification".into())
                .spawn_scoped(scope, verify_other)
                .ok()
        });
        let first = verify_model(&english, ENGLISH);
        let second = match task {
            Some(task) => task.join().ok().flatten(),
            None => verify_other(),
        };
        (first, second)
    });
    let _english_files = english_files.ok_or("Install Veya from Downloads.")?;
    let threads = thread::available_parallelism()
        .map_or(1, |n| inference_threads(n.get()))
        .to_string();
    let mut args: Vec<&OsStr> = vec![
        "--model".as_ref(),
        english.as_os_str(),
        "--runtime".as_ref(),
        runtime.as_os_str(),
        "--threads".as_ref(),
        threads.as_ref(),
    ];
    if let Some((other, _)) = &second {
        args.extend([OsStr::new("--multilingual"), other.as_os_str()]);
    }
    let worker = spawn_verified(&dir.join("veya-worker.exe"), hash, &args)?;
    let (jobs, queue) = mpsc::sync_channel::<Job>(1);
    let mut client = Client {
        worker,
        jobs,
        id: 0,
        anonymous,
        multilingual: second.is_some(),
        #[cfg(test)]
        last_route: None,
    };
    let mut input = client.worker.stdin.take().ok_or(CLOSED)?;
    let mut output = BufReader::new(client.worker.stdout.take().ok_or(CLOSED)?);
    drop(client.worker.stderr.take());

    // Windows anonymous pipes can block on writes as well as reads. One I/O
    // thread drains abandoned replies, so cancelling does not reload the models.
    thread::Builder::new()
        .name("Veya IPC".into())
        .spawn(move || {
            for job in queue {
                if job.id != 0 && (input.write_all(&job.line).is_err() || input.flush().is_err()) {
                    break;
                }
                drop(job.line);
                let Some(response) = frame(&mut output, job.id) else {
                    break;
                };
                let _ = job.reply.send(response);
            }
        })
        .map_err(|_| CLOSED)?;
    match client.exchange(Vec::new(), &AtomicBool::new(false), Duration::from_secs(30))? {
        Frame::Ready {
            ready: true,
            version: 1,
        } => Ok(client),
        _ => Err(INVALID.into()),
    }
}

// On the 32-thread desktop, eight intra-op threads reduced uncached p95
// without changing decisions. Preserve the previous cap on smaller hosts.
fn inference_threads(available: usize) -> usize {
    if available >= 16 {
        8
    } else {
        available.clamp(1, 6)
    }
}

impl Client {
    pub fn multilingual(&self) -> bool {
        self.multilingual
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.worker.try_wait(), Ok(None))
    }

    fn next_id(&mut self) -> u64 {
        self.id = (self.id % MAX_ID) + 1;
        self.id
    }

    fn stop(&mut self) {
        if self.worker.kill().is_ok() {
            let _ = self.worker.wait();
        }
    }

    fn exchange(
        &mut self,
        line: Vec<u8>,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<Frame, String> {
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let mut job = Job {
            id: self.id,
            line,
            reply: tx,
        };
        let start = Instant::now();
        // A just-cancelled job can still occupy the slot until the pipe thread
        // wakes. Clearing the session must wait for it within the same deadline.
        loop {
            match self.jobs.try_send(job) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    self.stop();
                    return Err(CLOSED.into());
                }
                Err(mpsc::TrySendError::Full(pending)) => job = pending,
            }
            if start.elapsed() >= timeout {
                self.stop();
                return Err("Veya timed out.".into());
            }
            thread::sleep(Duration::from_millis(1));
            if cancel.load(Ordering::Acquire) {
                return Err(CANCELLED.into());
            }
        }
        match wait(rx, cancel, timeout.saturating_sub(start.elapsed())) {
            Ok(frame) => Ok(frame),
            Err(CANCELLED) => Err(CANCELLED.into()),
            Err(error) => {
                self.stop();
                Err(error.into())
            }
        }
    }

    pub fn choose(
        &mut self,
        text: &str,
        instructions: &str,
        options: &[(String, String)],
        min_confidence: f64,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        self.choose_in(text, instructions, options, min_confidence, None, cancel)
    }

    pub fn choose_in(
        &mut self,
        text: &str,
        instructions: &str,
        options: &[(String, String)],
        min_confidence: f64,
        language: Option<crate::synth::Language>,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        let id = self.next_id();
        let line = request(
            id,
            text,
            instructions,
            options,
            min_confidence,
            self.anonymous,
            language,
        )?;
        let reply = self.exchange(line, cancel, Duration::from_secs(10))?;
        #[cfg(test)]
        {
            self.last_route = match &reply {
                Frame::Selection {
                    model,
                    cached,
                    reason,
                    ..
                }
                | Frame::Abstention {
                    model,
                    cached,
                    reason,
                    ..
                } => Some((model.clone(), *cached, reason.clone())),
                _ => None,
            };
        }
        let result = reply.decision(
            options,
            min_confidence,
            self.anonymous,
            self.multilingual,
            language,
        );
        if matches!(result, Err(INVALID)) {
            self.stop();
        }
        result.map_err(String::from)
    }

    pub fn clear(&mut self) -> Result<(), String> {
        let id = self.next_id();
        let line = format!("{{\"id\":{id},\"op\":\"clear\"}}\n").into_bytes();
        if matches!(
            self.exchange(line, &AtomicBool::new(false), Duration::from_secs(10)),
            Ok(Frame::Cleared { cleared: true, .. })
        ) {
            return Ok(());
        }
        self.stop();
        Err(CLOSED.into())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait(
    rx: Receiver<Frame>,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<Frame, &'static str> {
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED);
        }
        let Some(left) = timeout.checked_sub(start.elapsed()) else {
            return Err("Veya timed out.");
        };
        match rx.recv_timeout(left.min(Duration::from_millis(3))) {
            Ok(_) if cancel.load(Ordering::Acquire) => return Err(CANCELLED),
            Ok(frame) => return Ok(frame),
            Err(RecvTimeoutError::Disconnected) => return Err(CLOSED),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn request(
    id: u64,
    text: &str,
    instructions: &str,
    options: &[(String, String)],
    min: f64,
    anonymous: bool,
    language: Option<crate::synth::Language>,
) -> Result<Vec<u8>, &'static str> {
    let mut labels = HashSet::new();
    if !(0.0..=1.0).contains(&min)
        || !(1..=90).contains(&options.len())
        || options.iter().any(|(name, _)| {
            name.trim().is_empty()
                || name == "other"
                || name.len() > 512
                || name.chars().any(char::is_control)
                || !labels.insert(name)
        })
    {
        return Err(INVALID_REQUEST);
    }
    // Preserve the measured AppRoles order. The worker hashes complete requests
    // and stores labels only when this session permits local memory.
    #[derive(Serialize)]
    struct Selection<'a> {
        id: u64,
        op: &'static str,
        state: &'a str,
        instructions: &'a str,
        options: &'a [(String, String)],
        min_confidence: f64,
        language: &'static str,
        verify_order: bool,
        canonical_order: bool,
        cache: bool,
    }
    // Most commands fit in a single KiB. Bound the write as we serialize,
    // including JSON escaping, without zeroing a maximum-size frame per turn.
    struct Body(Vec<u8>);
    impl Write for Body {
        fn write(&mut self, part: &[u8]) -> std::io::Result<usize> {
            if part.len() > LIMIT - self.0.len() {
                return Err(std::io::ErrorKind::InvalidInput.into());
            }
            self.0.extend_from_slice(part);
            Ok(part.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut body = Body(Vec::with_capacity(1024));
    serde_json::to_writer(
        &mut body,
        &Selection {
            id,
            op: "select",
            state: text,
            instructions,
            options,
            min_confidence: min,
            language: match language {
                Some(crate::synth::Language::English) => "en",
                Some(crate::synth::Language::Norwegian) => "nb",
                None => "auto",
            },
            verify_order: false,
            canonical_order: false,
            cache: !anonymous,
        },
    )
    .map_err(|_| INVALID_REQUEST)?;
    body.0.push(b'\n');
    Ok(body.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn leave_cpu_capacity_for_the_desktop() {
        for (threads, chosen) in [(1, 1), (4, 4), (6, 6), (8, 6), (12, 6), (16, 8), (32, 8)] {
            assert_eq!(inference_threads(threads), chosen);
        }
    }

    fn catalog() -> Vec<(String, String)> {
        [
            ("payment", "billing, payments and charges"),
            ("delivery", "shipping, tracking and delivery"),
            ("access", "account login and password problems"),
        ]
        .map(|(id, description)| (id.into(), description.into()))
        .to_vec()
    }

    #[test]
    fn manifests_contain_only_unique_local_model_files() {
        for manifest in [ENGLISH, MULTILINGUAL] {
            let mut names = std::collections::HashSet::new();
            for &(name, size, hash) in manifest {
                assert!(matches!(
                    name,
                    "model.onnx"
                        | "model.onnx.data"
                        | "tokenizer/tokenizer.json"
                        | "rl_agent_config.json"
                ));
                assert!(names.insert(name.to_ascii_lowercase()));
                assert!(
                    size > 0 && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                );
            }
            assert_eq!(names.len(), 4);
        }
    }

    #[test]
    fn requests_are_bounded_and_keep_evaluated_order() {
        let options = catalog();
        let bytes = request(1, "A\nB", "Which?", &options, 0.8, true, None).unwrap();
        let request_body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(request_body["options"], json!(options));
        assert_eq!(request_body["language"], "auto");
        for (lang, tag) in [
            (crate::synth::Language::English, "en"),
            (crate::synth::Language::Norwegian, "nb"),
        ] {
            let request = request(1, "Near", "Which?", &options, 0.8, false, Some(lang)).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&request).unwrap()["language"],
                tag
            );
        }
        for key in ["cache", "verify_order", "canonical_order"] {
            assert_eq!(request_body[key], false);
        }
        for label in ["payment", "other", "   ", "a\nb"] {
            let mut bad = catalog();
            bad[1].0 = label.into();
            assert!(request(1, "", "", &bad, 0.8, false, None).is_err());
        }
        assert!(request(1, "", "", &options, f64::NAN, false, None).is_err());
        assert!(request(1, &"ø".repeat(LIMIT / 2), "", &options, 0.8, false, None).is_err());
    }

    #[test]
    fn invalid_frames_and_stale_ids_are_rejected() {
        for line in [
            "{\"id\":4,\"cleared\":true}",
            "{\"id\":5,\"cleared\":true}\n",
            "{\"id\":4,\"id\":4,\"cleared\":true}\n",
            "{\"id\":4,\"extra\":true,\"cleared\":true}\n",
            "{\"id\":4,\"cleared\":true}\n{}\n",
        ] {
            assert!(frame(&mut BufReader::new(line.as_bytes()), 4).is_none());
        }
        let long = " ".repeat(LIMIT) + "{\"id\":4,\"cleared\":true}\n";
        assert!(frame(&mut BufReader::new(long.as_bytes()), 4).is_none());
    }

    #[test]
    fn replies_require_named_fields() {
        for (id, line) in [
            (0, "[true,1]\n"),
            (1, "[1,true]\n"),
            (
                1,
                "[1,\"english\",false,1,\"selected\",\"access\",0.95,0.85]\n",
            ),
        ] {
            assert!(frame(&mut BufReader::new(line.as_bytes()), id).is_none());
        }
    }

    #[test]
    fn reply_limit_excludes_the_entire_line_ending() {
        for ending in ["\n", "\r\n"] {
            for size in [LIMIT, LIMIT + 1] {
                let mut bytes = br#"{"id":4,"cleared":true}"#.to_vec();
                bytes.resize(size, b' ');
                bytes.extend_from_slice(ending.as_bytes());
                let reply = frame(&mut BufReader::new(&bytes[..]), 4);
                assert_eq!(reply.is_some(), size == LIMIT, "{size} {ending:?}");
            }
        }
    }

    #[test]
    fn replies_respect_explicit_language_and_english_only_fallback() {
        use crate::synth::Language::{English, Norwegian};
        let decode = |model: &str, installed: bool, language: Option<crate::synth::Language>| {
            let reply = json!({"id":1,"model":model,"cached":false,"passes":1,"reason":"no_match"});
            serde_json::from_value::<Frame>(reply).unwrap().decision(
                &catalog(),
                0.8,
                false,
                installed,
                language,
            )
        };
        assert_eq!(decode("english", false, Some(Norwegian)), Ok(None));
        assert_eq!(decode("english", true, Some(English)), Ok(None));
        assert_eq!(decode("multilingual", true, Some(Norwegian)), Ok(None));
        assert_eq!(decode("multilingual", true, None), Ok(None));
        assert_eq!(decode("english", true, Some(Norwegian)), Err(INVALID));
        assert_eq!(decode("multilingual", true, Some(English)), Err(INVALID));
    }

    #[test]
    fn only_decisions_for_live_labels_above_threshold_are_accepted() {
        let good = json!({"id":1,"model":"english","cached":false,"choice":"access",
            "confidence":0.95,"margin":0.85,"passes":1,"reason":"selected"});
        let decode = |reply| {
            serde_json::from_value::<Frame>(reply).unwrap().decision(
                &catalog(),
                0.8,
                true,
                false,
                None,
            )
        };
        assert_eq!(decode(good.clone()).unwrap().as_deref(), Some("access"));
        let selected = serde_json::from_value::<Frame>(good.clone()).unwrap();
        let norwegian = Some(crate::synth::Language::Norwegian);
        assert_eq!(
            selected.decision(&catalog(), 0.8, true, true, norwegian),
            Err(INVALID)
        );
        for (key, value) in [
            ("cached", json!(true)),
            ("passes", json!(2)),
            ("model", json!("multilingual")),
            ("choice", json!("new_label")),
            ("confidence", json!(0.72)),
            ("margin", json!(0.0)),
            ("reason", json!("no_match")),
        ] {
            let mut altered = good.clone();
            altered[key] = value;
            assert!(decode(altered).is_err());
        }
        let abstain =
            json!({"id":1,"model":"english","cached":false,"passes":1,"reason":"no_match"});
        assert_eq!(decode(abstain), Ok(None));
    }

    #[test]
    fn cancellation_wins_even_if_reply_is_already_queued() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(Frame::Cleared {
            id: 1,
            cleared: true,
        })
        .unwrap();
        assert!(matches!(
            wait(rx, &AtomicBool::new(true), Duration::from_secs(1)),
            Err(CANCELLED)
        ));
        let (_tx, rx) = mpsc::sync_channel(1);
        assert!(wait(rx, &AtomicBool::new(false), Duration::ZERO).is_err());
    }

    #[test]
    #[ignore = "requires a verified Veya install, GLIDE_TEST_VEYA_DIR and GLIDE_TEST_VEYA_HASH"]
    fn real_worker() {
        let dir = PathBuf::from(std::env::var_os("GLIDE_TEST_VEYA_DIR").unwrap());
        let digest = std::env::var("GLIDE_TEST_VEYA_HASH").unwrap();
        let mut client = open(&dir, &digest, false).unwrap();
        let options = catalog();
        let prompt = "Which support team should take this request?";
        let state = "I paid twice for the same order.";
        let cancel = AtomicBool::new(false);
        let query = |client: &mut Client, hit| {
            let id = client.next_id();
            let data = request(id, state, prompt, &options, 0.75, false, None).unwrap();
            let result = client
                .exchange(data, &cancel, Duration::from_secs(5))
                .unwrap();
            assert!(matches!(&result, Frame::Selection{cached,..} if *cached==hit));
            assert_eq!(
                result
                    .decision(&options, 0.75, false, client.multilingual, None)
                    .unwrap()
                    .as_deref(),
                Some("payment")
            );
        };
        query(&mut client, false);
        query(&mut client, true);
        // Simulate the caller disappearing while the pipe thread processes a
        // request. The next response must still match its own correlation ID.
        let id = client.next_id();
        let line = request(id, state, prompt, &options, 0.75, false, None).unwrap();
        let (reply, abandoned) = mpsc::sync_channel(1);
        drop(abandoned);
        client.jobs.send(Job { id, line, reply }).unwrap();
        client.clear().unwrap();
        query(&mut client, false);
        assert_eq!(
            client
                .choose(state, prompt, &options, 0.75, &cancel)
                .unwrap()
                .as_deref(),
            Some("payment")
        );
        assert!(
            client
                .choose(state, prompt, &options, 0.75, &AtomicBool::new(true))
                .is_err()
        );
        if std::env::var_os("CLICKY_VEYA_MULTILINGUAL").is_some() {
            assert!(client.multilingual);
            assert_eq!(
                client
                    .choose(
                        "Jeg har glemt passordet til kontoen min.",
                        prompt,
                        &options,
                        0.75,
                        &cancel
                    )
                    .unwrap()
                    .as_deref(),
                Some("access")
            );
        }
    }
}
