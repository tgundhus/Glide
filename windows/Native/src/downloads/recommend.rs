//! Read-only setup suggestions. Installation still verifies every artifact.
use super::{
    Pack, REPLY,
    audit::{self, Status},
    checkpoint, voice, whisper,
};
use Pack::{English, Multilingual, ReplyVoices, Vosk, WhisperSmall, WhisperTurbo};
use std::{path::Path, thread};
use windows_sys::Win32::{
    Globalization::GetUserDefaultUILanguage,
    System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
};

#[derive(Default)]
pub struct Plan {
    pub packs: Vec<Pack>,
    pub network_bytes: u64,
    /// Missing Veya files after extracting the supplied archives, not download bytes.
    pub local_bytes: u64,
    pub summary: String,
    pub unavailable: Option<String>,
    pub blocked: Vec<(Pack, &'static str)>,
}

pub(crate) fn whisper_supported() -> bool {
    std::is_x86_feature_detected!("avx2")
        && std::is_x86_feature_detected!("fma")
        && std::is_x86_feature_detected!("f16c")
}

struct Device {
    whisper: bool,
    threads: usize,
    ram: u64,
    english_ui: bool,
}

impl Device {
    fn current() -> Self {
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: The structure is initialized with its byte count and writable.
        let known = unsafe { GlobalMemoryStatusEx(&mut memory) } != 0;
        // SAFETY: No arguments. The low 10 bits of LANGID identify the primary language.
        let english_ui = unsafe { GetUserDefaultUILanguage() } & 0x03ff == 0x09;
        Self {
            whisper: whisper_supported(),
            threads: thread::available_parallelism().map_or(1, usize::from),
            ram: if known { memory.ullTotalPhys } else { 0 },
            english_ui,
        }
    }

    fn speech(
        &self,
        mode: &str,
        state: &impl Fn(Pack) -> State,
    ) -> Result<(Pack, State), &'static str> {
        let explicit = match mode {
            "fast" => return Ok((Vosk, state(Vosk))),
            "auto" | "en" | "no" => Some(WhisperSmall),
            "turbo-auto" | "turbo-en" | "turbo-no" => Some(WhisperTurbo),
            "" => None,
            _ => return Err("Choose a speech model in Voice."),
        };
        if !self.whisper {
            if explicit.is_none() && self.english_ui {
                return Ok((Vosk, state(Vosk)));
            }
            return Err("Whisper needs AVX2, FMA and F16C. Vosk supports English only.");
        }
        if let Some(pack) = explicit {
            return Ok((pack, state(pack)));
        }
        let turbo = state(WhisperTurbo);
        if matches!(turbo, State::Ready | State::Repair) {
            return Ok((WhisperTurbo, turbo));
        }
        let small = state(WhisperSmall);
        if matches!(small, State::Ready | State::Repair) {
            return Ok((WhisperSmall, small));
        }
        if self.english_ui && state(Vosk) == State::Ready {
            return Ok((Vosk, State::Ready));
        }
        // Allow for hardware-reserved memory on 16 GB PCs. The thresholds
        // only choose a default, never override an explicit selection.
        if self.threads >= 6 && self.ram >= 15 << 30 {
            Ok((WhisperTurbo, turbo))
        } else {
            Ok((WhisperSmall, small))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ready,
    Missing,
    // Best installed tries a size-matching Whisper model before any fallback.
    // Repair it first even if another engine happens to be installed too.
    Repair,
    NotSupplied,
    Blocked(&'static str),
}

// Use the independent audit results, including a failed digest on a file of
// the expected size. Only probe local installation sources and speech DLLs.
fn status(
    dir: &Path,
    pack: Pack,
    checked: &[(Pack, Status)],
    file_size: impl Fn(&Path) -> Option<u64>,
) -> State {
    let needed = match checked.iter().find(|(p, _)| *p == pack).map(|v| v.1) {
        Some(Status::Ready) if matches!(pack, English | Multilingual) => return State::Ready,
        Some(Status::Ready) => State::Ready,
        Some(Status::Missing) => State::Missing,
        Some(Status::Repair) => State::Repair,
        Some(Status::Unavailable) => {
            return State::Blocked("Check the model location in Downloads.");
        }
        None => return State::Blocked("Check the models in Downloads first."),
    };
    if matches!(pack, English | Multilingual) {
        let (_, name, _, limit) = checkpoint(pack);
        match file_size(&dir.join(name)) {
            Some(n) if n > 0 && n <= limit => return needed,
            None if pack == Multilingual && needed == State::Missing => return State::NotSupplied,
            _ => return State::Blocked("Extract the full Glide ZIP to install or repair Veya."),
        }
    }
    if pack == ReplyVoices && file_size(&dir.join("onnxruntime.dll")) != Some(16_462_648) {
        return State::Blocked("Run Glide Setup again to restore the voice runtime.");
    }
    let (library, files) = match pack {
        Vosk => (dir.to_owned(), voice::VOSK_DLLS),
        WhisperSmall | WhisperTurbo => (dir.join(r"runtimes\win-x64"), voice::WHISPER_DLLS),
        _ => return needed,
    };
    if files
        .iter()
        .all(|(name, _)| file_size(&library.join(name)).is_some_and(|n| n > 0))
    {
        needed
    } else {
        State::Blocked("Run Glide Setup again to restore the speech runtime.")
    }
}

fn expanded(pack: Pack) -> u64 {
    checkpoint(pack).2.iter().map(|entry| entry.1).sum()
}

impl Plan {
    fn warn(&mut self, reason: &str) {
        self.unavailable.get_or_insert_with(|| reason.to_owned());
    }

    fn add_veya(&mut self, english: State, multi: State) {
        if let State::Blocked(reason) = english {
            self.warn(reason);
            return;
        }
        let add_english = matches!(english, State::Missing | State::Repair);
        if add_english {
            self.local_bytes += expanded(English);
        }
        if let State::Blocked(reason) = multi {
            self.warn(reason);
        }
        if matches!(multi, State::Missing | State::Repair) {
            self.packs.push(Multilingual);
            self.local_bytes += expanded(Multilingual);
        } else if add_english {
            self.packs.push(English);
        }
    }

    fn add_online(&mut self, pack: Pack, state: State) {
        match state {
            State::Ready | State::NotSupplied => (),
            State::Blocked(reason) => self.warn(reason),
            State::Missing | State::Repair => {
                self.packs.push(pack);
                self.network_bytes += match pack {
                    WhisperSmall | WhisperTurbo => whisper(pack).1,
                    Vosk => 41_000_000, // Variable ZIP size. Same estimate as download progress.
                    ReplyVoices => REPLY.iter().map(|asset| asset.size).sum(),
                    _ => unreachable!(),
                };
            }
        }
    }
}

fn recommend(device: &Device, mode: &str, state: impl Fn(Pack) -> State) -> Plan {
    let mut plan = Plan::default();
    plan.add_veya(state(English), state(Multilingual));
    match device.speech(mode, &state) {
        Ok((_, State::Blocked(reason))) | Err(reason) => {
            plan.summary = "Typed commands available".into();
            plan.warn(reason);
        }
        Ok((pack, status)) => {
            let lang = match mode {
                "en" | "turbo-en" | "fast" => "English",
                "no" | "turbo-no" => "Norwegian",
                _ if pack == Vosk => "English",
                _ => "Auto language",
            };
            let name = match pack {
                WhisperTurbo => "Whisper Turbo",
                Vosk => "Vosk",
                _ => pack.name(),
            };
            let reason = match pack {
                _ if status == State::Ready => "installed",
                _ if status == State::Repair => "repair needed",
                _ if !mode.is_empty() => "your selection",
                WhisperTurbo => "6+ CPU threads",
                WhisperSmall => "lower memory use",
                _ => "lightweight",
            };
            plan.summary = format!("{lang} · {name} · {reason}");
            plan.add_online(pack, status);
            if pack == Vosk
                && mode.is_empty()
                && !device.whisper
                && [WhisperTurbo, WhisperSmall]
                    .iter()
                    .any(|&p| matches!(state(p), State::Ready | State::Repair))
            {
                plan.warn("Choose Vosk in Voice. This PC cannot run the installed Whisper model.");
            }
        }
    }
    plan.add_online(ReplyVoices, state(ReplyVoices));
    plan
}

pub fn plan(dir: &Path, voice_mode: &str, checked: &[(Pack, Status)]) -> Plan {
    let device = Device::current();
    let components: Vec<_> = super::packs()
        .iter()
        .map(|&p| (p, status(dir, p, checked, audit::local_file_size)))
        .collect();
    let get = |p| components.iter().find(|(pack, _)| *pack == p).unwrap().1;
    let mut plan = recommend(&device, voice_mode, get);
    // Individual buttons must respect the same prerequisites as guided setup.
    for &(pack, state) in &components {
        let why = match pack {
            WhisperSmall | WhisperTurbo | Pack::Meeting if !device.whisper => "Unsupported CPU",
            Multilingual if matches!(get(English), State::Blocked(_)) => "Needs Veya English",
            Pack::Meeting if matches!(get(WhisperTurbo), State::Blocked(_)) => {
                "Needs Whisper Turbo"
            }
            _ if checked.contains(&(pack, Status::Unavailable)) => "Check location",
            _ if matches!(state, State::Blocked(_) | State::NotSupplied) => match pack {
                English | Multilingual => "Needs Glide bundle",
                _ => "Needs Glide runtime",
            },
            _ => continue,
        };
        plan.blocked.push((pack, why));
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use State::{Blocked, Missing, Ready};

    fn desktop() -> Device {
        Device {
            whisper: true,
            threads: 8,
            ram: 16 << 30,
            english_ui: true,
        }
    }

    #[test]
    fn fresh_setup_counts_only_network_assets_as_downloads() {
        let plan = recommend(&desktop(), "", |_| Missing);
        assert_eq!(plan.packs, [Multilingual, WhisperTurbo, ReplyVoices]);
        assert_eq!(plan.network_bytes, 874_188_075 + 148_969_856);
        assert_eq!(plan.local_bytes, 602_912_380 + 959_414_398);
        assert!(plan.unavailable.is_none());
        for (ram, threads) in [(0, 12), (8, 16), (32, 4)] {
            let pc = Device {
                ram: ram << 30,
                threads,
                ..desktop()
            };
            let plan = recommend(&pc, "", |_| Missing);
            assert_eq!(plan.packs, [Multilingual, WhisperSmall, ReplyVoices]);
            assert_eq!(plan.network_bytes, 264_464_607 + 148_969_856);
        }
    }

    #[test]
    fn completed_audit_is_authoritative_and_unavailable_paths_are_not_reopened() {
        let checked = [(English, Status::Ready), (ReplyVoices, Status::Unavailable)];
        for pack in [English, ReplyVoices, WhisperSmall] {
            let actual = status(Path::new("unused"), pack, &checked, |_| {
                panic!("unexpected file probe")
            });
            if pack == English {
                assert_eq!(actual, Ready);
            } else {
                assert!(matches!(actual, Blocked(_)));
            }
        }
    }

    #[test]
    fn optional_language_archive_is_only_optional_before_first_install() {
        let dir = Path::new(r"C:\Glide\runtime");
        let source = |pack, result, bytes| status(dir, pack, &[(pack, result)], |_| bytes);
        assert_eq!(
            source(Multilingual, Status::Missing, None),
            State::NotSupplied
        );
        for (pack, result, bytes) in [
            (English, Status::Missing, None),
            (Multilingual, Status::Repair, None),
            (Multilingual, Status::Missing, Some(0)),
            (Multilingual, Status::Missing, Some(u64::MAX)),
        ] {
            let unavailable = source(pack, result, bytes);
            assert!(matches!(unavailable, Blocked(_)));
            let plan = recommend(
                &desktop(),
                "",
                |p| if p == pack { unavailable } else { Ready },
            );
            assert!(plan.unavailable.is_some());
            assert_eq!(plan.local_bytes, 0);
        }
        let plan = recommend(&desktop(), "", |p| match p {
            English | Multilingual => source(p, Status::Repair, Some(10)),
            _ => Ready,
        });
        assert_eq!(plan.packs, [Multilingual]);
        assert_eq!(plan.local_bytes, 602_912_380 + 959_414_398);
    }

    #[test]
    fn speech_repairs_require_local_dlls() {
        let dir = Path::new(r"C:\Glide\runtime");
        let checked = [(WhisperTurbo, Status::Repair), (Vosk, Status::Missing)];
        let repair = status(dir, WhisperTurbo, &checked, |file| {
            assert_eq!(file.parent().unwrap(), dir.join(r"runtimes\win-x64"));
            Some(1)
        });
        assert_eq!(repair, State::Repair);
        assert!(matches!(status(dir, Vosk, &checked, |_| None), Blocked(_)));
    }

    #[test]
    fn offline_expansion_reuses_each_existing_checkpoint() {
        for (en, multi, expected, bytes) in [
            (Missing, State::NotSupplied, vec![English], 602_912_380),
            (Missing, Ready, vec![English], 602_912_380),
            (Ready, Missing, vec![Multilingual], 959_414_398),
            (Ready, Ready, vec![], 0),
        ] {
            let plan = recommend(&desktop(), "", |p| match p {
                English => en,
                Multilingual => multi,
                _ => Ready,
            });
            assert_eq!(plan.packs, expected);
            assert_eq!(plan.network_bytes, 0);
            assert_eq!(plan.local_bytes, bytes);
        }
        let plan = recommend(&desktop(), "", |p| match p {
            English => Blocked("Missing English archive"),
            Multilingual => Missing,
            _ => Ready,
        });
        assert!(plan.packs.is_empty());
        assert_eq!(plan.unavailable.as_deref(), Some("Missing English archive"));
    }

    #[test]
    fn preserve_installed_and_explicit_engines() {
        let ready = |pack| if pack == WhisperTurbo { Missing } else { Ready };
        assert!(recommend(&desktop(), "", ready).packs.is_empty());
        let plan = recommend(&desktop(), "turbo-no", ready);
        assert_eq!(plan.packs, [WhisperTurbo]);
        assert!(plan.summary.contains("Norwegian"));
        for (mode, pack) in [
            ("auto", WhisperSmall),
            ("fast", Vosk),
            ("turbo-en", WhisperTurbo),
        ] {
            let plan = recommend(
                &desktop(),
                mode,
                |p| if p == pack { Missing } else { Ready },
            );
            assert_eq!(plan.packs, [pack]);
        }
        let plan = recommend(&desktop(), "", |p| match p {
            WhisperTurbo | WhisperSmall => Blocked("Missing speech runtime"),
            Vosk => Missing,
            _ => Ready,
        });
        assert!(plan.packs.is_empty());
        assert_eq!(plan.unavailable.as_deref(), Some("Missing speech runtime"));
    }

    #[test]
    fn audit_repair_targets_the_active_engine_without_touching_the_others() {
        let repair = |p| {
            if p == WhisperTurbo {
                State::Repair
            } else {
                Ready
            }
        };
        let plan = recommend(&desktop(), "", repair);
        assert_eq!(plan.packs, [WhisperTurbo]);
        assert_eq!(plan.network_bytes, 874_188_075);
        assert!(recommend(&desktop(), "no", repair).packs.is_empty());
        assert!(recommend(&desktop(), "fast", repair).packs.is_empty());
    }

    #[test]
    fn english_fallback_requires_a_suitable_language_and_no_explicit_whisper() {
        let mut pc = Device {
            whisper: false,
            ..desktop()
        };
        let plan = recommend(&pc, "", |_| Missing);
        assert_eq!(plan.packs, [Multilingual, Vosk, ReplyVoices]);
        assert_eq!(plan.network_bytes, 41_000_000 + 148_969_856);
        for mode in ["auto", "no", "turbo-no", "en"] {
            let plan = recommend(&pc, mode, |_| Missing);
            assert_eq!(plan.packs, [Multilingual, ReplyVoices]);
            assert!(plan.unavailable.is_some());
        }
        pc.english_ui = false;
        let plan = recommend(&pc, "", |_| Missing);
        assert_eq!(plan.packs, [Multilingual, ReplyVoices]);
        assert!(plan.unavailable.is_some());
        assert!(recommend(&pc, "fast", |_| Missing).packs.contains(&Vosk));
    }
}
