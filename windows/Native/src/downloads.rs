//! Install the same pinned model artifacts consumed by the native engines.
//! Settings probes are cheap. Installation and inference verify the actual bytes.
mod archive;
mod assets;
mod http;
mod stage;

use crate::{synth::voices, veya, voice};
use assets::{Asset, REPLY, SPEAKER};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const DATA: &str = r"Clicky\models";
const VOSK: &str = "vosk-model-small-en-us-0.15";
const REPLIES: &str = r"replies\v1";
const SPEAKERS: &str = r"speakers\sortformer-v2";
const INVALID: &str = "Model verification failed. Get a fresh copy and try again.";
const IO: &str = "Glide couldn't install these files. Check disk space and permissions.";
const LOCAL: &str = "Choose a local folder without shortcuts or linked directories.";
const CANCELLED: &str = "Installation cancelled.";
const NETWORK: &str = "Download interrupted. Check your connection and try again.";
const BUNDLED: &str = "Run Glide Setup again to repair the bundled model.";
const CUSTOM: &str = "Check the custom model path and restart Glide.";
const SPEAKER_REPAIR: &str = "Repair Meeting Assistant in Downloads.";
type Result<T> = std::result::Result<T, String>;
type Pin = (&'static str, u64, &'static str);
static INSTALLING: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pack {
    English,
    Multilingual,
    Vosk,
    WhisperSmall,
    WhisperTurbo,
    ReplyVoices,
    Meeting,
}

pub fn packs() -> &'static [Pack] {
    use Pack::*;
    &[
        English,
        Multilingual,
        Vosk,
        WhisperSmall,
        WhisperTurbo,
        ReplyVoices,
        Meeting,
    ]
}

impl Pack {
    pub fn name(self) -> &'static str {
        match self {
            Self::English => "Veya English",
            Self::Multilingual => "Veya multilingual",
            Self::Vosk => "Vosk English",
            Self::WhisperSmall => "Whisper Small",
            Self::WhisperTurbo => "Whisper Large v3 Turbo",
            Self::ReplyVoices => "Reply voices",
            Self::Meeting => "Meeting Assistant",
        }
    }

    pub fn size(self) -> &'static str {
        match self {
            Self::English => "603 MB",
            Self::Multilingual => "960 MB",
            Self::Vosk => "41 MB",
            Self::WhisperSmall => "265 MB",
            Self::WhisperTurbo => "875 MB",
            Self::ReplyVoices => "149 MB",
            Self::Meeting => "156 MB + Turbo",
        }
    }

    pub fn size_at(self, dir: &Path) -> &'static str {
        if self == Self::Multilingual {
            return match (
                checkpoint_present(Self::English, dir),
                checkpoint_present(Self::Multilingual, dir),
            ) {
                (false, false) => "1.56 GB incl. English",
                (false, true) => Self::English.size(),
                _ => self.size(),
            };
        }
        if self != Self::Meeting {
            return self.size();
        }
        match (installed(Self::WhisperTurbo, dir), speakers_installed()) {
            (true, true) => "Installed",
            (true, false) => "156 MB",
            (false, true) => Self::WhisperTurbo.size(),
            (false, false) => "1.03 GB",
        }
    }
}

fn models() -> Result<PathBuf> {
    Ok(veya::local_app_data().ok_or(IO)?.join(DATA))
}

pub(crate) fn speaker_directory() -> Result<PathBuf> {
    Ok(models()?.join(SPEAKERS))
}

fn sized(path: &Path, size: u64) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == size)
}

pub(crate) fn speakers_installed() -> bool {
    speaker_directory().is_ok_and(|base| {
        base.join("nemo-speech.exe").is_file()
            && SPEAKER[1..]
                .iter()
                .all(|f| sized(&base.join(f.name), f.size))
    })
}

pub(crate) fn verified_speaker_pack(dir: &Path, cancel: &AtomicBool) -> Result<Vec<File>> {
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    let mut locks = voices::pin_directory(dir).map_err(|_| SPEAKER_REPAIR)?;
    locks.extend(
        voices::verify_tree(dir, 36, 173_967_299, assets::SPEAKER_TREE)
            .map_err(|_| SPEAKER_REPAIR)?,
    );
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    Ok(locks)
}

struct Location {
    path: PathBuf,
    read_only: Option<&'static str>,
}

fn location(pack: Pack, dir: &Path, relative: &str) -> Result<Location> {
    let variable = match pack {
        Pack::English => Some("CLICKY_VEYA_MODEL"),
        Pack::Multilingual => Some("CLICKY_VEYA_MULTILINGUAL"),
        Pack::Vosk => Some("CLICKY_VOICE_MODEL"),
        _ => None,
    };
    if let Some(path) = variable
        .and_then(std::env::var_os)
        .filter(|s| pack == Pack::Vosk || !s.to_string_lossy().trim().is_empty())
    {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err(CUSTOM.into());
        }
        return Ok(Location {
            path,
            read_only: Some(CUSTOM),
        });
    }
    let bundled = dir.join("models").join(relative);
    if pack != Pack::Vosk && bundled.is_dir() {
        return Ok(Location {
            path: bundled,
            read_only: Some(BUNDLED),
        });
    }
    Ok(Location {
        path: models()?.join(relative),
        read_only: None,
    })
}

fn checkpoint(pack: Pack) -> (&'static str, &'static str, &'static [Pin], u64) {
    match pack {
        Pack::English => (
            r"veya\english",
            "veya-english-int8.zip",
            veya::ENGLISH,
            605_000_000,
        ),
        Pack::Multilingual => (
            r"veya\multilingual",
            "veya-multilingual-int8.zip",
            veya::MULTILINGUAL,
            965_000_000,
        ),
        _ => unreachable!(),
    }
}

fn whisper(pack: Pack) -> Pin {
    if pack == Pack::WhisperSmall {
        voice::SMALL
    } else {
        voice::TURBO
    }
}

fn checkpoint_present(pack: Pack, dir: &Path) -> bool {
    let (relative, _, files, _) = checkpoint(pack);
    location(pack, dir, relative).is_ok_and(|loc| {
        files
            .iter()
            .all(|(name, size, _)| sized(&loc.path.join(name), *size))
    })
}

pub fn installed(pack: Pack, dir: &Path) -> bool {
    match pack {
        Pack::English => checkpoint_present(Pack::English, dir),
        Pack::Multilingual => {
            checkpoint_present(Pack::English, dir) && checkpoint_present(Pack::Multilingual, dir)
        }
        Pack::Vosk => location(pack, dir, VOSK).is_ok_and(|loc| {
            voice::VOSK_FILES
                .iter()
                .all(|(name, _)| loc.path.join(name).is_file())
        }),
        Pack::WhisperSmall | Pack::WhisperTurbo => {
            let (name, size, _) = whisper(pack);
            sized(&dir.join("models").join(name), size)
                || models().is_ok_and(|base| sized(&base.join(name), size))
        }
        Pack::ReplyVoices => location(pack, dir, REPLIES).is_ok_and(|loc| {
            sized(&loc.path.join("espeak-ng.dll"), 380_928)
                && loc.path.join(r"espeak-ng-data\phondata").is_file()
                && loc.path.join("NOTICE.txt").is_file()
                && REPLY[1..]
                    .iter()
                    .all(|f| sized(&loc.path.join(f.name), f.size))
        }),
        Pack::Meeting => speakers_installed() && installed(Pack::WhisperTurbo, dir),
    }
}

pub fn install(
    pack: Pack,
    dir: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
) -> Result<()> {
    install_pack(pack, dir, cancel, &mut progress, true)
}

// Unattended setup is offline and additive. Replacing damaged or customized
// checkpoints requires an explicit Repair in Downloads.
pub(crate) fn add_bilingual(dir: &Path) -> Result<()> {
    install_pack(
        Pack::Multilingual,
        dir,
        &AtomicBool::new(false),
        &mut |_| {},
        false,
    )
}

fn install_pack(
    pack: Pack,
    dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(String),
    allow_repair: bool,
) -> Result<()> {
    let _guard = INSTALLING
        .try_lock()
        .map_err(|_| "Another installation is running.")?;
    let mut job = Job {
        cancel,
        progress,
        deadline: Instant::now() + Duration::from_secs(30 * 60),
    };
    job.check()?;
    match pack {
        Pack::English => job.veya(pack, dir, allow_repair)?,
        Pack::Multilingual => {
            // The bilingual worker always opens English first. Check both
            // sources and the combined free space before publishing either.
            let mut bytes = 0;
            for required in [Pack::English, Pack::Multilingual] {
                if !checkpoint_present(required, dir) {
                    let (relative, archive, files, _) = checkpoint(required);
                    if let Some(reason) = location(required, dir, relative)?.read_only {
                        return Err(reason.into());
                    }
                    if !dir.join(archive).is_file() {
                        return Err(format!("Place {archive} in Glide’s runtime folder."));
                    }
                    bytes += files.iter().map(|(_, size, _)| size).sum::<u64>();
                }
            }
            if bytes > 0 {
                stage::space(&veya::local_app_data().ok_or(IO)?, bytes)?;
            }
            job.veya(Pack::English, dir, allow_repair)?;
            job.veya(Pack::Multilingual, dir, allow_repair)?;
        }
        Pack::Vosk => job.vosk(dir)?,
        Pack::WhisperSmall | Pack::WhisperTurbo => job.whisper(pack, dir)?,
        Pack::ReplyVoices => {
            job.deadline = Instant::now() + Duration::from_secs(20 * 60);
            job.runtime(pack, dir)?;
        }
        Pack::Meeting => {
            // Avoid downloading the first 875 MB if both parts won't fit.
            if !installed(Pack::WhisperTurbo, dir) && !speakers_installed() {
                stage::space(
                    &veya::local_app_data().ok_or(IO)?,
                    voice::TURBO.1 + 173_967_299 + SPEAKER[0].size,
                )?;
            }
            job.whisper(Pack::WhisperTurbo, dir)?;
            job.deadline = Instant::now() + Duration::from_secs(15 * 60);
            job.runtime(pack, dir)?;
        }
    }
    (job.progress)("Installed".into());
    Ok(())
}

struct Job<'a> {
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(String),
    deadline: Instant,
}

impl Job<'_> {
    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            Err(CANCELLED.into())
        } else if Instant::now() >= self.deadline {
            Err("Installation timed out. Please try again.".into())
        } else {
            Ok(())
        }
    }

    fn report(&mut self, text: &str) -> Result<()> {
        (self.progress)(text.into());
        self.check()
    }

    fn copy(
        &mut self,
        mut input: impl Read,
        mut output: impl Write,
        max: u64,
        digest: Option<&str>,
        mut progress: Option<&mut Progress>,
        input_error: &str,
    ) -> Result<u64> {
        let mut hash = Sha256::new();
        let mut count = 0;
        let mut buffer = vec![0u8; max.clamp(1, 128 * 1024) as usize];
        loop {
            self.check()?;
            let read = input.read(&mut buffer).map_err(|_| input_error)?;
            if read == 0 {
                break;
            }
            count += read as u64;
            if count > max {
                return Err(INVALID.into());
            }
            if digest.is_some() {
                hash.update(&buffer[..read]);
            }
            output.write_all(&buffer[..read]).map_err(|_| IO)?;
            if let Some(p) = &mut progress {
                p.done += read as u64;
                let percent = (p.done * 100 / p.total).min(100);
                if percent > p.shown {
                    p.shown = percent;
                    (self.progress)(format!("{} · {percent}%", p.label));
                }
            }
        }
        if digest.is_some_and(|expected| format!("{:X}", hash.finalize()) != expected) {
            return Err(INVALID.into());
        }
        self.check()?;
        Ok(count)
    }

    fn verify_file(&mut self, path: &Path, size: Option<u64>, digest: &str) -> Result<()> {
        let _parents = voices::pin_directory(path.parent().ok_or(LOCAL)?).map_err(|_| LOCAL)?;
        let (file, actual) = voices::lease(path, false).map_err(|_| INVALID)?;
        if actual == 0 || size.map_or(actual > 80_000_000, |expected| actual != expected) {
            return Err(INVALID.into());
        }
        self.copy(file, io::sink(), actual, Some(digest), None, INVALID)?;
        Ok(())
    }

    fn download(&mut self, asset: &Asset, path: &Path, progress: &mut Progress) -> Result<File> {
        self.check()?;
        let mut file = stage::create(path)?;
        let remote = http::get(asset)?;
        let size = self.copy(
            remote,
            &mut file,
            asset.size,
            Some(asset.sha256),
            Some(progress),
            NETWORK,
        )?;
        if size != asset.size && !asset.variable_size() {
            return Err(INVALID.into());
        }
        file.sync_all().map_err(|_| IO)?;
        file.rewind().map_err(|_| IO)?;
        Ok(file)
    }

    fn veya(&mut self, pack: Pack, dir: &Path, allow_repair: bool) -> Result<()> {
        let location = location(pack, dir, checkpoint(pack).0)?;
        self.install_checkpoint(pack, dir, location, allow_repair)
    }

    fn install_checkpoint(
        &mut self,
        pack: Pack,
        dir: &Path,
        location: Location,
        allow_repair: bool,
    ) -> Result<()> {
        let (_, name, files, max) = checkpoint(pack);
        let repair = location.path.try_exists().map_err(|_| IO)?;
        if repair {
            self.report("Checking Veya")?;
            let _locks = voices::pin_directory(&location.path).map_err(|_| LOCAL)?;
            if files.iter().all(|(name, size, digest)| {
                self.verify_file(
                    &location.path.join(name.replace('/', "\\")),
                    Some(*size),
                    digest,
                )
                .is_ok()
            }) {
                return Ok(());
            }
            self.check()?;
            if !allow_repair {
                return Err("Open Downloads to repair the existing Veya model.".into());
            }
        }
        if let Some(reason) = location.read_only {
            return Err(reason.into());
        }
        let _source = voices::pin_directory(dir).map_err(|_| LOCAL)?;
        let (archive, size) = voices::lease(&dir.join(name), false)
            .map_err(|_| format!("Place {name} in Glide’s runtime folder."))?;
        if size == 0 || size > max {
            return Err(INVALID.into());
        }
        let total = files.iter().map(|(_, bytes, _)| bytes).sum();
        let stage = stage::Stage::new(&location.path, total)?;
        self.report("Checking the Veya archive")?;
        archive::checkpoint(self, archive, &stage, files)?;
        self.check()?;
        stage.publish(repair)
    }

    fn vosk(&mut self, dir: &Path) -> Result<()> {
        let location = location(Pack::Vosk, dir, VOSK)?;
        let repair = location.path.try_exists().map_err(|_| IO)?;
        if repair {
            self.report("Checking Vosk")?;
            let _locks = voices::pin_directory(&location.path).map_err(|_| LOCAL)?;
            if voice::VOSK_FILES.iter().all(|(name, digest)| {
                self.verify_file(&location.path.join(name.replace('/', "\\")), None, digest)
                    .is_ok()
            }) {
                return Ok(());
            }
            self.check()?;
        }
        if let Some(reason) = location.read_only {
            return Err(reason.into());
        }
        let stage = stage::Stage::new(&location.path, 130_000_000)?;
        self.report("Downloading Vosk")?;
        let input = self.download(
            &assets::VOSK,
            &stage.archive(),
            &mut Progress::new("Vosk", 41_000_000),
        )?;
        archive::runtime(self, input, &stage, Pack::Vosk)?;
        self.check()?;
        stage.publish(repair)
    }

    fn whisper(&mut self, pack: Pack, dir: &Path) -> Result<()> {
        let (name, size, digest) = whisper(pack);
        let bundled = dir.join("models").join(name);
        let destination = models()?.join(name);
        self.report("Checking Whisper")?;
        for file in [&bundled, &destination] {
            if sized(file, size) && self.verify_file(file, Some(size), digest).is_ok() {
                return Ok(());
            }
            self.check()?;
        }
        if bundled.exists() && bundled == destination {
            return Err(BUNDLED.into());
        }
        let stage = stage::Stage::new(&destination, size)?;
        let file = assets::whisper(pack);
        self.report("Downloading Whisper")?;
        self.download(
            &file,
            &stage.payload(),
            &mut Progress::new(pack.name(), file.size),
        )?;
        self.check()?;
        stage.publish_file()
    }

    fn runtime(&mut self, pack: Pack, dir: &Path) -> Result<()> {
        let (location, files, notice, text, bytes) = match pack {
            Pack::ReplyVoices => (
                location(pack, dir, REPLIES)?,
                REPLY,
                "NOTICE.txt",
                assets::NOTICE,
                144_867_245,
            ),
            Pack::Meeting => (
                Location {
                    path: speaker_directory()?,
                    read_only: None,
                },
                SPEAKER,
                "ATTRIBUTION.txt",
                assets::ATTRIBUTION,
                173_967_299,
            ),
            _ => unreachable!(),
        };
        let verify = |path: &Path, cancel: &AtomicBool| -> Result<()> {
            if pack == Pack::Meeting {
                verified_speaker_pack(path, cancel)?;
            } else {
                let _locks = voices::pin_directory(path).map_err(|_| LOCAL)?;
                voices::verify_tree(path, 401, bytes, voices::TREE).map_err(|_| INVALID)?;
            }
            Ok(())
        };
        let repair = location.path.try_exists().map_err(|_| IO)?;
        if repair {
            self.report("Checking installed files")?;
            if verify(&location.path, self.cancel).is_ok() {
                return Ok(());
            }
            self.check()?;
        }
        if let Some(reason) = location.read_only {
            return Err(reason.into());
        }
        let stage = stage::Stage::new(&location.path, bytes + files[0].size)?;
        self.report(&format!("Downloading {}", pack.name()))?;
        let mut progress = Progress::new(pack.name(), files.iter().map(|f| f.size).sum());
        let input = self.download(&files[0], &stage.archive(), &mut progress)?;
        let folder = archive::runtime(self, input, &stage, pack)?;
        for asset in &files[1..] {
            self.download(asset, &stage.payload().join(asset.name), &mut progress)?;
        }
        stage::create(&stage.payload().join(notice))?
            .write_all(text.as_bytes())
            .map_err(|_| IO)?;
        self.report("Checking installed files")?;
        verify(&stage.payload(), self.cancel)?;
        self.check()?;
        drop(folder);
        stage.publish(repair)
    }
}

struct Progress {
    label: &'static str,
    total: u64,
    done: u64,
    shown: u64,
}

impl Progress {
    fn new(label: &'static str, total: u64) -> Self {
        Self {
            label,
            total,
            done: 0,
            shown: 0,
        }
    }
}

#[cfg(test)]
mod tests;
